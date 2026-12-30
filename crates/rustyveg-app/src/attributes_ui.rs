//! Only what is chosen of the clip copied, pasted on others ([`rveg_engine::attributes`]): a window
//! that shows all it has, with a box for each thing, and the same ones one by one in the menu of the
//! clips. The same window takes them away.
//!
//! What the last copy of clips holds is kept here, so that Ctrl+C is all there is to know: the clip
//! itself is pasted with Ctrl+V, its settings with another key.

use eframe::egui::{self, Align2, Key, Modifiers};
use rveg_core::i18n::{self, n_};
use rveg_core::{Envelope, PluginRef, Time, tr, trn};
use rveg_engine::attributes::{self, Attributes, How, Part};
use rveg_engine::{AudioEvent, Fade, Id, Registry, VideoEvent};

use crate::app::State;
use crate::keys::{self, Cmd};
use crate::{icons, theme, user_file};

/// What is kept from one time to the next: the boxes not checked, and how things are pasted.
const FILE: &str = "paste.json";
const WIDTH: f32 = 400.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Doing {
    Paste,
    Remove,
}

#[derive(Default)]
pub struct Settings {
    /// Of the last clip copied, and of how many copied together it is the first.
    copied: Option<(Attributes, usize)>,
    loaded: bool,
    /// Not wanted, when they are pasted.
    left_out: Vec<Part>,
    /// Not to be removed: chosen again each time.
    spared: Vec<Part>,
    how: How,
    open: Option<Doing>,
}

impl Settings {
    /// Those of the clips `ids`, just copied.
    pub fn copy(st: &mut State, ids: &[Id]) {
        let p = &st.doc.project;
        let first = attributes::first(p, ids).and_then(|id| Attributes::of(p, &st.rt, id));
        st.attributes.copied = first.map(|a| (a, attributes::count(p, ids)));
    }

    fn load(&mut self) {
        if !std::mem::replace(&mut self.loaded, true)
            && let Some(text) = user_file::read(FILE)
        {
            self.read(&text);
        }
    }

    fn read(&mut self, text: &str) {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return };
        self.left_out = json["left_out"].as_array().map(|l| l.iter().filter_map(|id| Part::of_id(id.as_str()?)).collect()).unwrap_or_default();
        let on = |name: &str| json[name].as_bool().unwrap_or(false);
        self.how = How { after: on("after"), stretched: on("stretched") };
    }

    fn text(&self) -> String {
        let left_out: Vec<&str> = self.left_out.iter().map(|p| p.id()).collect();
        serde_json::json!({ "left_out": left_out, "after": self.how.after, "stretched": self.how.stretched }).to_string()
    }

    /// The boxes not checked.
    fn unwanted(&mut self, doing: Doing) -> &mut Vec<Part> {
        match doing {
            Doing::Paste => &mut self.left_out,
            Doing::Remove => &mut self.spared,
        }
    }
}

pub fn name(part: Part) -> &'static str {
    match part {
        Part::Frame => tr!("Pan/Crop"),
        Part::Fx => tr!("Effects"),
        Part::Colors => tr!("Color grade"),
        Part::Opacity => tr!("Opacity and blend mode"),
        Part::Text => tr!("Style of the text"),
        Part::Speed => tr!("Speed"),
        Part::Fades => tr!("Fades"),
        Part::Volume => tr!("Volume"),
        Part::SoundFx => tr!("Audio effects"),
        Part::Pitch => tr!("Pitch"),
        Part::SoundFades => tr!("Fades of the sound"),
    }
}

/// What it carries, where its name does not say it all.
fn hint(part: Part) -> &'static str {
    match part {
        Part::Frame => tr!("The frame and its keyframes, the flips and the bars. On a picture of another size, it shows the same place"),
        Part::Text => tr!("The font, the size, the colors and the animation. Each title keeps its words and its place"),
        Part::Speed => tr!("The speed curve, the playback rate and the resampling. The clips keep their length on the timeline"),
        Part::Volume => tr!("The volume and its points. In a recording with several sounds, each one goes on the same sound of the other clip"),
        _ => "",
    }
}

// ---- What a clip has, in a few words ------------------------------------------------------------

fn effects(registry: &Registry, chain: &[PluginRef]) -> String {
    let name = |r: &PluginRef| registry.info(&r.plugin).map_or_else(|| r.name.clone(), |i| i18n::tr(i.name).to_owned());
    chain.iter().map(name).filter(|n| !n.is_empty()).collect::<Vec<_>>().join(", ")
}

fn keyframes(n: usize) -> String {
    trn!("{n} keyframe", "{n} keyframes", n)
}

fn points(n: usize) -> String {
    trn!("{n} point", "{n} points", n)
}

fn speed(rate: f64, velocity: Option<&Envelope<f64>>) -> String {
    let rate = ((rate - 1.0).abs() > rveg_engine::CLOCK).then(|| format!("×{rate:.2}"));
    let curve = velocity.map(|v| if v.is_constant() { format!("{:.0}%", v.value_at(Time::ZERO) * 100.0) } else { points(v.keys().len()) });
    rate.into_iter().chain(curve).collect::<Vec<_>>().join(" · ")
}

fn fades(fade_in: Fade, fade_out: Fade) -> String {
    let said = |f: Fade, name: &str| (!f.is_none()).then(|| format!("{name} {}", tr!("{n} s", n = (f.length.seconds() * 100.0).round() / 100.0)));
    said(fade_in, tr!("Fade-in")).into_iter().chain(said(fade_out, tr!("Fade-out"))).collect::<Vec<_>>().join(" · ")
}

fn of_picture(registry: &Registry, e: &VideoEvent, part: Part) -> String {
    match part {
        Part::Frame => e.pan_crop.as_ref().filter(|p| !p.is_still()).map_or_else(String::new, |p| keyframes(p.frame.keys().len())),
        Part::Fx => effects(registry, &e.fx.iter().filter(|f| f.plugin != rveg_engine::subtitles::TITLE).cloned().collect::<Vec<_>>()),
        Part::Opacity => {
            let opacity = if e.opacity.is_constant() { format!("{:.0}%", e.opacity.value_at(Time::ZERO) * 100.0) } else { keyframes(e.opacity.keys().len()) };
            if e.blend == Default::default() { opacity } else { format!("{opacity} · {}", i18n::tr(e.blend.label())) }
        }
        Part::Text => {
            let font = e.fx.iter().find(|f| f.plugin == rveg_engine::subtitles::TITLE).and_then(|f| f.params.get("font"));
            if let Some(rveg_core::ParamValue::Text(font)) = font { font.clone() } else { String::new() }
        }
        Part::Speed => speed(e.playback_rate, e.velocity.as_ref()),
        Part::Fades => fades(e.fade_in, e.fade_out),
        _ => String::new(),
    }
}

fn of_sound(registry: &Registry, e: &AudioEvent, part: Part) -> String {
    match part {
        Part::Speed => speed(e.playback_rate, e.velocity.as_ref()),
        Part::Volume => e.volume.as_ref().map_or_else(|| format!("{:+.1} dB", e.gain_db), |v| points(v.keys().len())),
        Part::SoundFx => effects(registry, &e.fx),
        Part::Pitch => crate::pitch::text(e.semitones),
        Part::SoundFades => fades(e.fade_in, e.fade_out),
        _ => String::new(),
    }
}

/// What the clip copied has there.
fn about(registry: &Registry, a: &Attributes, part: Part) -> String {
    if let Some(e) = a.picture.as_ref().filter(|_| !part.is_sound()) {
        return of_picture(registry, e, part);
    }
    let mut all: Vec<String> = Vec::new();
    for text in a.sounds.iter().map(|e| of_sound(registry, e, part)).filter(|t| !t.is_empty()) {
        if !all.contains(&text) {
            all.push(text);
        }
    }
    all.join(" · ")
}

// ---- Doing it -----------------------------------------------------------------------------------

/// Pastes `parts` of the clip copied on the clips `ids`.
pub fn paste(st: &mut State, ids: &[Id], parts: &[Part]) {
    let Some((copied, _)) = &st.attributes.copied else {
        st.status = tr!("Nothing to paste: copy a clip first (Ctrl+C)").into();
        return;
    };
    let (copied, how, rt) = (copied.clone(), st.attributes.how, st.rt.clone());
    let mut n = 0;
    st.doc.edit(n_("Paste settings"), |p| n = copied.give(p, &rt, ids, parts, how));
    st.status = if n == 0 { tr!("These clips have no use for these settings").into() } else { trn!("Settings of “{name}” pasted on {n} clip", "Settings of “{name}” pasted on {n} clips", n, name = short(&copied.name)) };
}

fn remove(st: &mut State, ids: &[Id], parts: &[Part]) {
    let mut n = 0;
    st.doc.edit(n_("Remove settings"), |p| n = attributes::clear(p, ids, parts));
    st.status = trn!("Settings removed from {n} clip", "Settings removed from {n} clips", n);
}

/// A name that may be the words of a title.
fn short(name: &str) -> String {
    const MOST: usize = 40;
    if name.chars().count() <= MOST { name.to_owned() } else { format!("{}…", name.chars().take(MOST).collect::<String>().trim_end()) }
}

/// Opens the window that pastes them, if a clip was copied.
pub fn choose(st: &mut State) {
    st.attributes.load();
    if st.attributes.copied.is_none() {
        st.status = tr!("Nothing to paste: copy a clip first (Ctrl+C)").into();
        return;
    }
    st.attributes.open = Some(Doing::Paste);
}

/// Opens the window that takes them away.
pub fn choose_removed(st: &mut State) {
    if attributes::present(&st.doc.project, &st.selection).is_empty() {
        st.status = if st.selection.is_empty() { tr!("Select clips first").into() } else { tr!("These clips are as new: there is nothing to remove").into() };
        return;
    }
    st.attributes.spared.clear();
    st.attributes.open = Some(Doing::Remove);
}

/// What Enter does in the window, once more than nothing is chosen.
fn go(st: &mut State, doing: Doing) {
    let parts = wanted(st, doing);
    let ids = st.selection.clone();
    if parts.is_empty() || ids.is_empty() {
        return;
    }
    match doing {
        Doing::Paste => paste(st, &ids, &parts),
        Doing::Remove => remove(st, &ids, &parts),
    }
    st.attributes.open = None;
}

/// The parts there are, whose box is checked.
fn wanted(st: &mut State, doing: Doing) -> Vec<Part> {
    let there = there(st, doing);
    let unwanted = st.attributes.unwanted(doing);
    there.into_iter().filter(|p| !unwanted.contains(p)).collect()
}

/// The parts that can be chosen.
fn there(st: &State, doing: Doing) -> Vec<Part> {
    match doing {
        Doing::Paste => st.attributes.copied.as_ref().map_or_else(Vec::new, |(a, _)| Part::ALL.into_iter().filter(|p| a.has(*p)).collect()),
        Doing::Remove => attributes::present(&st.doc.project, &st.selection),
    }
}

/// Enter and Esc of the window, taken before the shortcuts.
pub fn keys(st: &mut State, ctx: &egui::Context) {
    // During a drag on the timeline, Esc is for the drag.
    let Some(doing) = st.attributes.open.filter(|_| !ctx.input(|i| i.pointer.any_down())) else { return };
    let take = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
    if take(Key::Escape) {
        st.attributes.open = None;
    } else if take(Key::Enter) {
        go(st, doing);
    }
}

// ---- The menu of the clips ----------------------------------------------------------------------

/// In the menu of the clips `ids`. `true`: done.
pub fn menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let mut done = false;
    if let Some((copied, _)) = st.attributes.copied.clone() {
        let mut chosen = None;
        ui.menu_button(tr!("Paste settings"), |ui| {
            ui.label(theme::note(tr!("From “{name}”", name = short(&copied.name))));
            for part in Part::ALL.into_iter().filter(|p| copied.has(*p)) {
                let about = about(&st.rt.registry, &copied, part);
                let button = ui.button(name(part));
                let button = if hint(part).is_empty() { button } else { button.on_hover_text(hint(part)) };
                if (if about.is_empty() { button } else { button.on_hover_text(about) }).clicked() {
                    chosen = Some(part);
                }
            }
            ui.separator();
            if ui.add(egui::Button::new(tr!("Choose…")).shortcut_text(keys::key_of(Cmd::PasteSettings))).clicked() {
                choose(st);
                done = true;
            }
        });
        if let Some(part) = chosen {
            st.attributes.load();
            paste(st, ids, &[part]);
            done = true;
        }
    } else {
        let button = egui::Button::new(tr!("Paste settings"));
        ui.add_enabled(false, button).on_disabled_hover_text(tr!("Copy a clip first (Ctrl+C): then its Pan/Crop, its effects, its colors, its speed or its volume can be pasted here, alone or together"));
    }
    if !attributes::present(&st.doc.project, ids).is_empty() && ui.add(egui::Button::new(tr!("Remove settings…")).shortcut_text(keys::key_of(Cmd::RemoveSettings))).clicked() {
        choose_removed(st);
        done = true;
    }
    done
}

// ---- The window ---------------------------------------------------------------------------------

/// Where the window opens: over the picture, as clips are chosen on the timeline meanwhile.
fn above_the_timeline(ctx: &egui::Context) -> egui::Pos2 {
    ctx.viewport_rect().lerp_inside(egui::vec2(0.5, 0.36))
}

pub fn show(st: &mut State, ctx: &egui::Context) {
    let Some(doing) = st.attributes.open else { return };
    let (mut closed, mut ready) = (false, false);
    let (icon, title) = match doing {
        Doing::Paste => (icons::PASTE, tr!("Paste settings")),
        Doing::Remove => (icons::TRASH, tr!("Remove settings")),
    };
    let window = egui::Window::new(title).id(egui::Id::unique("attributes")).title_bar(false).resizable(false).pivot(Align2::CENTER_CENTER).default_pos(above_the_timeline(ctx));
    window.show(ctx, |ui| {
        ui.set_width(WIDTH);
        closed = theme::window_head(ui, icon, title, true);
        let n = attributes::count(&st.doc.project, &st.selection);
        ui.label(match (&st.attributes.copied, doing) {
            (Some((a, 1)), Doing::Paste) => theme::note(tr!("From “{name}”", name = short(&a.name))),
            (Some((a, _)), Doing::Paste) => theme::note(tr!("From “{name}”, the first of the clips copied", name = short(&a.name))),
            _ => theme::note(tr!("These clips become as new for what is checked. The rest stays")),
        });
        boxes(ui, st, doing);
        if doing == Doing::Paste {
            ui.add_space(6.0);
            ways(ui, st);
        }
        let wanted = wanted(st, doing).len();
        theme::buttons(ui, |ui| {
            let text = match doing {
                _ if n == 0 => tr!("No clip selected").to_owned(),
                Doing::Paste => trn!("Paste on {n} clip", "Paste on the {n} clips", n),
                Doing::Remove => trn!("Remove from {n} clip", "Remove from {n} clips", n),
            };
            let button = theme::main_button(ui, n > 0 && wanted > 0, &text);
            ready = button.on_disabled_hover_text(if n == 0 { tr!("Select on the timeline the clips to change: this window stays open meanwhile") } else { tr!("Check at least one thing") }).clicked();
            closed |= theme::other_button(ui, tr!("Cancel")).clicked();
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let there = there(st, doing).len();
                let mut all = wanted == there;
                if ui.add_enabled(there > 0, egui::Checkbox::new(&mut all, tr!("Everything")).indeterminate(wanted > 0 && wanted < there)).changed() {
                    let every = self::there(st, doing);
                    let unwanted = st.attributes.unwanted(doing);
                    // From some of them to all of them; what this clip does not have is left as it was.
                    unwanted.retain(|p| !every.contains(p));
                    if wanted == there {
                        unwanted.extend(every);
                    }
                    keep(st, doing);
                }
            });
        });
    });
    if ready {
        go(st, doing);
    } else if closed {
        st.attributes.open = None;
    }
}

fn keep(st: &State, doing: Doing) {
    if doing == Doing::Paste {
        user_file::save(FILE, &st.attributes.text());
    }
}

/// A box for each thing, with what the clip has there.
fn boxes(ui: &mut egui::Ui, st: &mut State, doing: Doing) {
    let there = there(st, doing);
    let copied = st.attributes.copied.as_ref().filter(|_| doing == Doing::Paste).map(|c| c.0.clone());
    let listed = |part: &Part| match &copied {
        Some(a) => a.may_have(*part),
        None => there.contains(part),
    };
    // The speed of a sound alone goes with what it has.
    let alone = copied.as_ref().is_some_and(|a| a.picture.is_none());
    let mut changed = false;
    for (title, sound) in [(tr!("Picture"), false), (tr!("Sound"), true)] {
        let parts: Vec<Part> = Part::ALL.into_iter().filter(|p| (p.is_sound() || (alone && *p == Part::Speed)) == sound).filter(listed).collect();
        if parts.is_empty() {
            continue;
        }
        ui.add_space(6.0);
        ui.label(theme::strong(title));
        for part in parts {
            let has = there.contains(&part);
            let about = copied.as_ref().filter(|_| has).map_or_else(String::new, |a| about(&st.rt.registry, a, part));
            let unwanted = st.attributes.unwanted(doing);
            let mut on = has && !unwanted.contains(&part);
            ui.horizontal(|ui| {
                let resp = ui.add_enabled(has, egui::Checkbox::new(&mut on, name(part))).on_disabled_hover_text(tr!("The clip copied has nothing there"));
                let resp = if hint(part).is_empty() { resp } else { resp.on_hover_text(hint(part)) };
                if resp.changed() {
                    unwanted.retain(|p| *p != part);
                    if !on {
                        unwanted.push(part);
                    }
                    changed = true;
                }
                if !about.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.add(egui::Label::new(theme::note(about)).truncate()));
                }
            });
        }
    }
    if changed {
        keep(st, doing);
    }
}

/// How they are pasted.
fn ways(ui: &mut egui::Ui, st: &mut State) {
    let mut how = st.attributes.how;
    let effects = st.attributes.copied.as_ref().is_some_and(|(a, _)| a.has(Part::Fx) || a.has(Part::SoundFx));
    theme::grid(ui, "paste_ways", |ui| {
        if effects {
            theme::name(ui, tr!("Effects"));
            theme::choice(ui, &mut how.after, &[(false, tr!("Replace"), tr!("In place of the effects the clips have")), (true, tr!("Add"), tr!("After the effects the clips have"))]);
            ui.end_row();
        }
        theme::name(ui, tr!("Keyframes"));
        theme::choice(ui, &mut how.stretched, &[(false, tr!("Same times"), tr!("As far from the start of the clip as in the one they come from")), (true, tr!("Whole clip"), tr!("Closer together or further apart, to last as long as each clip"))]);
        ui.end_row();
    });
    if how != st.attributes.how {
        st.attributes.how = how;
        keep(st, Doing::Paste);
    }
}

/// Automatic captures: `settings:copy` keeps those of the selection, `settings:paste` and
/// `settings:remove` open the window, `settings:frame,fx` checks only these, `settings:go` does it.
pub fn automate(st: &mut State, what: &str) {
    match what {
        "copy" => {
            let ids = st.selection.clone();
            Settings::copy(st, &ids);
        }
        "paste" => choose(st),
        "remove" => choose_removed(st),
        "go" => {
            if let Some(doing) = st.attributes.open {
                go(st, doing);
            }
        }
        parts => {
            let kept: Vec<Part> = parts.split(',').filter_map(Part::of_id).collect();
            if let Some(doing) = st.attributes.open {
                *st.attributes.unwanted(doing) = Part::ALL.into_iter().filter(|p| !kept.contains(p)).collect();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rveg_engine::{Document, edit};

    use super::*;

    /// The demo project, a clip with colors and a speed curve, and another.
    fn state() -> (State, Id, Id) {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        let (a, b) = (st.doc.project.video_tracks[1].events[0].id, st.doc.project.video_tracks[1].events[1].id);
        let e = edit::video_event_mut(&mut st.doc.project, a).unwrap();
        e.grade = Some(rveg_video::color::Grade { exposure: Envelope::constant(0.7), ..Default::default() });
        e.velocity = Some(Envelope::constant(0.5));
        e.blend = rveg_video::blend::BlendMode::Screen;
        (st, a, b)
    }

    fn of(st: &State, id: Id) -> &VideoEvent {
        edit::video_event(&st.doc.project, id).unwrap()
    }

    #[test]
    fn only_what_is_checked_is_pasted_in_one_step() {
        let (mut st, a, b) = state();
        // Nothing copied: the window does not open.
        choose(&mut st);
        assert_eq!(st.attributes.open, None);
        Settings::copy(&mut st, &[a]);
        st.selection = vec![b];
        choose(&mut st);
        assert_eq!(st.attributes.open, Some(Doing::Paste));
        let before = of(&st, b).clone();
        st.attributes.left_out = vec![Part::Speed, Part::Opacity, Part::Frame, Part::Fx, Part::Fades];
        go(&mut st, Doing::Paste);
        let after = of(&st, b);
        assert_eq!(after.grade, of(&st, a).grade);
        assert_eq!((&after.velocity, after.blend, &after.fx, after.start, after.length), (&before.velocity, before.blend, &before.fx, before.start, before.length));
        // Done: the window goes away, and one undo takes it all back.
        assert_eq!(st.attributes.open, None);
        st.doc.undo();
        assert_eq!(of(&st, b), &before);
    }

    #[test]
    fn nothing_checked_or_no_clip_changes_nothing() {
        let (mut st, a, b) = state();
        Settings::copy(&mut st, &[a]);
        choose(&mut st);
        st.selection.clear();
        let before = st.doc.project.clone();
        go(&mut st, Doing::Paste);
        st.selection = vec![b];
        st.attributes.left_out = Part::ALL.to_vec();
        go(&mut st, Doing::Paste);
        // The window waits for something to do.
        assert_eq!((st.attributes.open, st.doc.project == before), (Some(Doing::Paste), true));
    }

    #[test]
    fn settings_are_removed_and_boxes_are_all_checked_again_next_time() {
        let (mut st, a, _) = state();
        st.selection = vec![a];
        choose_removed(&mut st);
        assert_eq!(st.attributes.open, Some(Doing::Remove));
        st.attributes.spared = vec![Part::Speed];
        go(&mut st, Doing::Remove);
        assert_eq!((of(&st, a).grade.is_none(), of(&st, a).velocity.is_some(), of(&st, a).blend), (true, true, Default::default()));
        choose_removed(&mut st);
        assert!(st.attributes.spared.is_empty());
        go(&mut st, Doing::Remove);
        assert!(of(&st, a).velocity.is_none());
        // Nothing left: the window has nothing to say.
        choose_removed(&mut st);
        assert_eq!(st.attributes.open, None);
    }

    #[test]
    fn the_boxes_are_kept_and_an_odd_file_is_not_believed() {
        let kept = Settings { left_out: vec![Part::Volume, Part::Frame], how: How { after: true, stretched: true }, ..Default::default() };
        let mut again = Settings::default();
        again.read(&kept.text());
        assert_eq!((again.left_out, again.how), (kept.left_out, kept.how));
        for text in ["", "[]", "{", r#"{"left_out": 3, "after": "yes"}"#, r#"{"left_out": ["frame", "unheard of", 4]}"#] {
            let mut s = Settings::default();
            s.read(text);
            assert!(s.how == How::default() && s.left_out.iter().all(|p| *p == Part::Frame), "{text}");
        }
    }

    #[test]
    fn the_window_says_what_the_clip_has() {
        let (mut st, a, _) = state();
        Settings::copy(&mut st, &[a]);
        let copied = st.attributes.copied.clone().unwrap().0;
        assert_eq!(about(&st.rt.registry, &copied, Part::Speed), "50%");
        assert_eq!(about(&st.rt.registry, &copied, Part::Opacity), "100% · Screen");
        // Drawn in both ways, with a clip chosen and without.
        let ctx = egui::Context::default();
        for (doing, ids) in [(Doing::Paste, vec![]), (Doing::Paste, vec![a]), (Doing::Remove, vec![a]), (Doing::Remove, vec![])] {
            (st.attributes.open, st.selection) = (Some(doing), ids);
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| show(&mut st, ui.ctx()));
            assert_eq!(st.attributes.open, Some(doing));
        }
    }

    #[test]
    fn enter_pastes_and_esc_closes_but_not_during_a_drag() {
        let (mut st, a, b) = state();
        Settings::copy(&mut st, &[a]);
        st.selection = vec![b];
        let ctx = egui::Context::default();
        let press = |st: &mut State, key: Key, drag: bool| {
            let pos = egui::pos2(5.0, 5.0);
            let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let mut events = vec![egui::Event::PointerMoved(pos), button(drag)];
            events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
            let _ = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| keys(st, ui.ctx()));
        };
        choose(&mut st);
        press(&mut st, Key::Escape, true);
        assert_eq!(st.attributes.open, Some(Doing::Paste));
        press(&mut st, Key::Escape, false);
        assert_eq!((st.attributes.open, of(&st, b).grade.is_none()), (None, true));
        choose(&mut st);
        press(&mut st, Key::Enter, false);
        assert_eq!((st.attributes.open, &of(&st, b).grade), (None, &of(&st, a).grade));
    }

    #[test]
    fn a_picture_is_turned_off_with_its_sounds_and_back_on() {
        let (mut st, a, b) = state();
        st.turn_clips(&[a]);
        assert!(of(&st, a).off && !of(&st, b).off);
        // One of the two is on: both are turned off first.
        st.turn_clips(&[a, b]);
        assert!(of(&st, a).off && of(&st, b).off);
        st.turn_clips(&[a, b]);
        assert!(!of(&st, a).off && !of(&st, b).off);
        st.doc.undo();
        assert!(of(&st, a).off && of(&st, b).off);
    }
}
