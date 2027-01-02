//! "Properties" panel: settings of the selection (event, track, media, project); and the
//! "Effects" panels (effect chain of an event, a track or a bus) and "Project"
//! (Ctrl+K).
//!
//! The effect settings windows are **generated** from the declaration of each plug-in's
//! parameters: a new effect needs no interface code.
//! An animated setting is edited at the cursor instant (a keyframe is created if needed,
//! as in Vegas).

use rveg_audio::around::AROUND;
use rveg_core::i18n::{n_, self, trc};
use rveg_core::{Curve, Envelope, FrameRate, Keyframe, Lerp, ParamKind, ParamValue, ParamValues, PluginInfo, PluginRef, Time, tr, trn};
use rveg_engine::edit::{self, Kind};
use rveg_engine::plugins::{called, name_of, reset, untouched, word_of};
use rveg_engine::transitions::{Overlap, overlap_of};
use rveg_engine::{Fade, MediaSource, MotionBlur, Pitch, ProgressKey, Project, Registry, Resample, SubtitleTrack, VideoEvent, progress_at, subtitles};
use eframe::egui::{self, Color32, RichText};

use rveg_video::flare;
use rveg_video::transition::{CROSSFADE_ID, PRESETS};

use crate::keys::{self, Cmd};
use crate::app::{FxTarget, State, fps_label};
use crate::color_ui::Pick;
use crate::compositing_ui::{BlendTarget, blend_menu};
use crate::dock::Tab;
use crate::theme::{self, grid};
use crate::hand::Grip;
use crate::icons;

type Changed = Option<&'static str>;

pub fn show(ui: &mut egui::Ui, st: &mut State) {
    let picked = st.picked_transitions();
    let changed = if let [o] = picked[..] {
        transition_ui(ui, st, o)
    } else if !picked.is_empty() {
        transitions_ui(ui, st, &picked)
    } else if st.selection.len() == 1 {
        let id = st.selection[0];
        if edit::video_event(&st.doc.project, id).is_some() {
            video_event(ui, st, id)
        } else if edit::audio_event(&st.doc.project, id).is_some() {
            audio_event(ui, st, id)
        } else {
            None
        }
    } else if st.selection.len() > 1 {
        theme::title(ui, icons::TRACKS, &trn!("{n} event", "{n} events", st.selection.len()), "");
        ui.label(theme::note(tr!(
            "Drag them together, split them ({split}), group them ({group}) or delete them ({delete}).",
            split = keys::said(Cmd::Split),
            group = keys::said(Cmd::Group),
            delete = keys::said(Cmd::Delete)
        )));
        ui.add_space(4.0);
        let ids = st.selection.clone();
        theme::flow(ui, |ui| {
            crate::moves_ui::menu(ui, st, &ids);
            crate::masks::menu(ui, st, &ids);
            crate::crosses::menu(ui, st, &ids);
            crate::rhythm::menu(ui, st, &ids);
            crate::pitch::menu(ui, st, &ids);
        });
        None
    } else if let Some((kind, track)) = st.selected_track {
        track_ui(ui, st, kind, track)
    } else if let Some(media) = st.selected_media {
        media_ui(ui, st, media)
    } else if !st.markers.chosen.is_empty() {
        crate::markers_ui::settings(ui, st)
    } else if let Some(bus) = st.selected_bus {
        crate::buses_ui::settings(ui, st, bus)
    } else if st.selected_master {
        crate::loud_ui::settings(ui, st)
    } else {
        project_ui(ui, st);
        None
    };
    if let Some(label) = changed {
        st.live(label);
    }
}

/// Changes the value of an envelope at instant `t`: all of a fixed value, the key present at that
/// instant, or a new key.
pub(crate) fn set_at<T: Lerp>(env: &mut Envelope<T>, t: Time, tolerance: Time, v: T) {
    if !env.is_animated() {
        let time = env.keys()[0].time;
        env.move_key(0, time, v);
    } else if let Some(i) = env.keys().iter().position(|k| (k.time - t).0.abs() <= tolerance.0) {
        let time = env.keys()[i].time;
        env.move_key(i, time, v);
    } else {
        env.place(t, v);
    }
}

pub(crate) fn half_frame(rate: FrameRate) -> Time {
    rate.frame_duration().scale(0.5)
}

/// An animatable real: slider + keyframe button.
pub(crate) fn float_env(ui: &mut egui::Ui, env: &mut Envelope<f32>, range: (f32, f32, f32), unit: &str, t: Time, rate: FrameRate) -> bool {
    float_value(ui, env, range, Says::Unit(unit), t, Some(rate))
}

/// How a number is written.
#[derive(Copy, Clone)]
enum Says<'a> {
    Unit(&'a str),
    /// By a plug-in of others: its identifier, and that of the setting.
    Plugin(&'static str, &'static str),
}

/// A number, with its keyframe button if it can be animated (`rate`: `None` if it cannot).
fn float_value(ui: &mut egui::Ui, env: &mut Envelope<f32>, (min, max, step): (f32, f32, f32), says: Says, t: Time, rate: Option<FrameRate>) -> bool {
    let mut changed = false;
    let unit = if let Says::Unit(unit) = says { unit } else { "" };
    ui.horizontal(|ui| {
        let id = ui.next_auto_id();
        let mut v = crate::hand::value(ui, id).filter(|_| rate.is_some()).unwrap_or_else(|| env.value_at(t));
        // Rounded when it is moved only: a value read between two keyframes is not a change.
        let decimals = (3 - (max - min).max(1e-3).log10().floor() as i32).clamp(1, 4) as usize;
        let by_times = min > 0.0 && (unit == "Hz" || unit == "s" && max / min >= 1000.0);
        let slider = crate::grip::slider_log(ui, by_times, &mut v, min..=max, |s| {
            let s = s.clamping(egui::SliderClamping::Edits).max_decimals(decimals).suffix(if unit.is_empty() { String::new() } else { format!(" {}", i18n::tr(unit)) });
            let s = if step > 0.0 { s.step_by(step as f64) } else { s };
            if let Says::Plugin(id, setting) = says {
                let written = move |v: f64, _| rveg_plugins::text(id, setting, v as f32).map_or_else(|| format!("{v:.2}"), |text| crate::plugins_ui::short(&text));
                let read = move |text: &str| rveg_plugins::value(id, setting, text).map(f64::from);
                return s.update_while_editing(false).custom_formatter(written).custom_parser(read);
            }
            if step > 0.0 && step.fract() == 0.0 { s.fixed_decimals(0) } else { s }
        });
        let at = |v: f32| if by_times { (v / min).max(f32::MIN_POSITIVE).ln() / (max / min).ln() } else { (v - min) / (max - min).max(f32::MIN_POSITIVE) };
        match rate {
            Some(rate) => changed |= crate::hand::set(ui, env, slider.changed().then_some(v), Grip { id, t, near: half_frame(rate), held: slider.dragged(), at: &at }),
            None if slider.changed() => {
                set_at(env, t, Time::ZERO, v);
                changed = true;
            }
            None => {}
        }
        // Some write more than there is room for.
        if let Says::Plugin(id, setting) = says
            && let Some(text) = rveg_plugins::text(id, setting, v).filter(|text| crate::plugins_ui::short(text) != *text)
        {
            slider.on_hover_text(text);
        }
        if let Some(rate) = rate {
            changed |= key_buttons(ui, env, v, t, rate);
        }
    });
    changed
}

/// The buttons that add a keyframe at `t` to a setting whose value there is `v`, and that take away all it has.
fn key_buttons(ui: &mut egui::Ui, env: &mut Envelope<f32>, v: f32, t: Time, rate: FrameRate) -> bool {
    let has_key = env.keys().iter().any(|k| (k.time - t).0.abs() <= half_frame(rate).0);
    let n = env.keys().len();
    let mut changed = false;
    ui.spacing_mut().item_spacing.x = 2.0;
    if theme::key(ui, env.is_animated() && has_key, tr!("Add a keyframe at the cursor (animate this setting)")).clicked() {
        edit::animate(env, t);
        changed = true;
    }
    if env.is_animated() && theme::tool(ui, icons::CLOSE, trn!("{n} keyframe — remove the animation (keep the current value)", "{n} keyframes — remove the animation (keep the current value)", n)).clicked() {
        *env = Envelope::constant(v);
        changed = true;
    }
    changed
}

/// What has a few values and nothing between them (on or off, one of a list), as `show` lets it be changed, with its
/// keyframe button if it can be animated: each value then holds until the next keyframe.
fn step_value(ui: &mut egui::Ui, spec: &rveg_core::ParamSpec, value: &mut ParamValue, t: Time, rate: Option<FrameRate>, show: impl FnOnce(&mut egui::Ui, &mut u32) -> bool) -> bool {
    ui.horizontal(|ui| {
        let (mut env, mut k) = (spec.stepped(Some(value)), spec.step(Some(value), t));
        let mut changed = show(ui, &mut k);
        if changed {
            set_at(&mut env, t, rate.map_or(Time::ZERO, half_frame), k as f32);
        }
        if let Some(rate) = rate {
            changed |= key_buttons(ui, &mut env, k as f32, t, rate);
        }
        if changed {
            *value = spec.of_steps(env);
        }
        changed
    })
    .inner
}

/// What can be animated among some settings, at the frame rate of the project.
#[derive(Copy, Clone)]
enum Moves {
    Nothing,
    Numbers(FrameRate),
    /// What is on or off, and what is chosen in a list, too: the settings of an effect.
    All(FrameRate),
}

impl Moves {
    fn numbers(self) -> Option<FrameRate> {
        if let Moves::Numbers(rate) | Moves::All(rate) = self { Some(rate) } else { None }
    }

    fn steps(self) -> Option<FrameRate> {
        if let Moves::All(rate) = self { Some(rate) } else { None }
    }
}

/// Generated settings of a plug-in.
fn params_ui(ui: &mut egui::Ui, info: &PluginInfo, values: &mut ParamValues, t: Time, rate: FrameRate) -> bool {
    params_ui_with(ui, info, &[], values, t, Moves::Numbers(rate), None)
}

/// The eyedropper of a chain's color settings: what is being picked, and the chain's effect
/// whose settings are shown.
struct Eyedropper<'a> {
    pick: &'a mut Option<Pick>,
    target: FxTarget,
    index: usize,
}

/// [`params_ui`], then the settings `extra` that every plug-in of its kind has (the mix of a video
/// effect). `rate`: `None` for settings that cannot be animated.
fn params_ui_with(ui: &mut egui::Ui, info: &PluginInfo, extra: &[rveg_core::ParamSpec], values: &mut ParamValues, t: Time, moves: Moves, dropper: Option<Eyedropper>) -> bool {
    sections_ui(ui, (info.id, info.params), rveg_video::fx::sections(info.id), extra, values, t, moves, dropper)
}

/// The settings of an element of an Open Flare.
pub(crate) fn element_ui(ui: &mut egui::Ui, e: &mut rveg_video::flare::Element, t: Time, rate: FrameRate) -> bool {
    sections_ui(ui, (flare::ELEMENT, e.kind.specs()), flare::ELEMENT_SECTIONS, &[], &mut e.values, t, Moves::Numbers(rate), None)
}

/// The settings of effect `index` of the video chain `target`, and what its points go with.
pub(crate) fn effect_ui(ui: &mut egui::Ui, st: &mut State, target: FxTarget, index: usize) -> bool {
    let (t, rate) = (crate::color_ui::local_time(st, target), st.doc.project.settings.frame_rate);
    let Some(fx) = crate::fx_library::chain_of_mut(&mut st.doc.project, target).and_then(|c| c.get_mut(index)) else { return false };
    let Some(info) = st.rt.registry.info(&fx.plugin) else { return false };
    let dropper = Eyedropper { pick: &mut st.pick, target, index };
    let mut changed = params_ui_with(ui, info, &[rveg_video::fx::MIX], &mut fx.params, t, Moves::All(rate), Some(dropper));
    if let Some(host) = crate::crosses::host(target) {
        changed |= crate::crosses::points_ui(ui, &mut st.crosses, host, index, info, fx);
    }
    changed
}

/// The settings `specs` of what `id` names, by section.
#[allow(clippy::too_many_arguments)]
fn sections_ui(ui: &mut egui::Ui, (id, specs): (&'static str, &'static [rveg_core::ParamSpec]), sections: &'static [(&'static str, &'static str)], extra: &[rveg_core::ParamSpec], values: &mut ParamValues, t: Time, moves: Moves, mut dropper: Option<Eyedropper>) -> bool {
    // The settings, then those of each section, then those every plug-in has.
    let starts: Vec<usize> = sections.iter().filter_map(|(first, _)| specs.iter().position(|s| s.id == *first)).collect();
    let mut parts: Vec<(Option<&'static str>, Vec<&rveg_core::ParamSpec>)> = vec![(None, specs[..starts.iter().copied().min().unwrap_or(specs.len())].iter().collect())];
    for (&start, (_, heading)) in starts.iter().zip(sections) {
        let end = starts.iter().copied().filter(|&i| i > start).min().unwrap_or(specs.len());
        parts.push((Some(*heading), specs[start..end].iter().collect()));
    }
    let last = if sections.is_empty() { &mut parts[0].1 } else {
        parts.push((None, Vec::new()));
        &mut parts.last_mut().expect("a part").1
    };
    last.extend(extra);
    let mut changed = false;
    for (k, (heading, specs)) in parts.into_iter().enumerate() {
        // A section is open while one of its settings is changed, until folded.
        let used = specs.iter().any(|s| values.get(s.id).is_some_and(|v| *v != s.default_value()));
        if specs.is_empty() || heading.is_some_and(|h| !theme::subfold(ui, (id, h), i18n::tr(h), used)) {
            continue;
        }
        changed |= specs_ui(ui, (id, k), &specs, values, t, moves, &mut dropper);
    }
    changed
}

/// The rows of a few settings of the plug-in `id`.
fn specs_ui(ui: &mut egui::Ui, id: (&'static str, usize), specs: &[&rveg_core::ParamSpec], values: &mut ParamValues, t: Time, moves: Moves, dropper: &mut Option<Eyedropper>) -> bool {
    let mut changed = false;
    grid(ui, &format!("{}/{}", id.0, id.1), |ui| {
        for spec in specs {
            let name = theme::name(ui, word_of(id.0, spec.label));
            if let Some(tip) = rveg_video::fx::tip(id.0, spec.id) {
                name.on_hover_text(i18n::tr(tip));
            }
            // We work on a copy: displaying a setting never modifies the project (a missing
            // or corrupted value equals the default; it is only written if the user changes it).
            let stored = values.get(spec.id);
            let ok = stored.is_some_and(|v| matches!(
                (&spec.kind, v),
                (ParamKind::Float { .. }, ParamValue::Float(_))
                    | (ParamKind::Toggle { .. }, ParamValue::Toggle(_) | ParamValue::Float(_))
                    | (ParamKind::Color { .. }, ParamValue::Color(_))
                    | (ParamKind::Choice { .. }, ParamValue::Choice(_) | ParamValue::Float(_))
                    | (ParamKind::Text { .. } | ParamKind::Font { .. } | ParamKind::Picture, ParamValue::Text(_))
            ));
            let mut value = if ok { stored.cloned().unwrap_or_else(|| spec.default_value()) } else { spec.default_value() };
            let before = changed;
            changed = false;
            match (&spec.kind, &mut value) {
                (ParamKind::Float { min, max, step, .. }, ParamValue::Float(env)) => changed |= float_value(ui, env, (*min, *max, *step), if rveg_plugins::is_plugin(id.0) { Says::Plugin(id.0, spec.id) } else { Says::Unit(spec.unit) }, t, moves.numbers()),
                (ParamKind::Toggle { .. }, value) => {
                    changed |= step_value(ui, spec, value, t, moves.steps(), |ui, k| {
                        let mut on = *k > 0;
                        let changed = ui.checkbox(&mut on, "").changed();
                        *k = on.into();
                        changed
                    });
                }
                (ParamKind::Color { .. }, ParamValue::Color(c)) => {
                    ui.horizontal(|ui| {
                        changed |= ui.color_edit_button_rgba_unmultiplied(c).changed();
                        if let Some(d) = dropper.as_mut() {
                            let me = Pick::FxColor { target: d.target, index: d.index, param: spec.id };
                            let on = *d.pick == Some(me);
                            if theme::toggle(ui, icons::PIPETTE, on, format!("{}\n{}", tr!("Eyedropper"), tr!("Then click the color to take in the preview, which shows the picture entering this effect meanwhile"))).clicked() {
                                *d.pick = if on { None } else { Some(me) };
                            }
                        }
                    });
                }
                (ParamKind::Choice { options, .. }, value) => {
                    changed |= step_value(ui, spec, value, t, moves.steps(), |ui, i| {
                        let mut changed = false;
                        let current = word_of(id.0, options.get(*i as usize).copied().unwrap_or("?"));
                        theme::combo((id.0, spec.id)).selected_text(current).show_ui(ui, |ui| {
                            for (k, o) in options.iter().enumerate() {
                                changed |= ui.selectable_value(i, k as u32, word_of(id.0, o)).changed();
                            }
                        });
                        changed
                    });
                }
                (ParamKind::Text { .. }, ParamValue::Text(s)) => changed |= ui.add(egui::TextEdit::multiline(s).desired_rows(2).desired_width(f32::INFINITY)).changed(),
                (ParamKind::Font { .. }, ParamValue::Text(s)) => changed |= crate::font_picker::pick(ui, (id.0, spec.id), s),
                (ParamKind::Picture, ParamValue::Text(s)) => changed |= crate::picture_ui::pick(ui, (id.0, spec.id), s),
                _ => {}
            }
            if changed {
                values.insert(spec.id.to_owned(), value);
            }
            changed |= before;
            ui.end_row();
        }
    });
    changed
}

#[derive(Copy, Clone)]
enum ChainKind {
    Video,
    Audio,
}

/// The library a chain is saved into, as one of the user's presets.
enum Library<'a> {
    Video(&'a mut crate::fx_library::FxLibrary),
    Audio(&'a mut crate::audio_library::AudioLibrary),
}

impl Library<'_> {
    /// The "Save as preset…" menu, for `chain`.
    fn save_menu(&mut self, ui: &mut egui::Ui, chain: &[PluginRef], suggestion: &str, status: &mut String) {
        match self {
            Library::Video(library) => {
                let Some(name) = library.shelf.name_menu(ui, suggestion) else { return };
                library.add_preset(&name, chain);
                *status = tr!("Preset “{name}” saved in the Video FX library", name = name);
            }
            Library::Audio(library) => {
                let Some(name) = library.shelf.name_menu(ui, suggestion) else { return };
                library.shelf.add_preset(&name, chain);
                *status = tr!("Preset “{name}” saved in the Audio FX library", name = name);
            }
        }
    }
}

/// What the Effects panel offers beyond editing a chain: presets, the clipboard and, for a video
/// one, what is adjusted in the preview.
struct ChainTools<'a> {
    library: Library<'a>,
    clipboard: &'a mut Vec<PluginRef>,
    status: &'a mut String,
    /// The eyedroppers of the chain's color settings, and the chain they pick for.
    pick: &'a mut Option<Pick>,
    target: FxTarget,
    /// The effect mask adjusted in the preview ([`crate::app::State::fx_mask`]).
    mask: &'a mut Option<(FxTarget, usize, usize)>,
    /// The shape being drawn in the preview.
    drawing: &'a mut Option<crate::masks::Drawing>,
    crosses: &'a mut crate::crosses::Crosses,
    cutouts: &'a mut crate::cutouts::Cutouts,
    /// The media of the clip that has the effects.
    media: Option<rveg_engine::Id>,
    /// The flare of the chain to open in its own panel.
    flare: &'a mut Option<usize>,
    /// The windows of the plug-ins of others.
    windows: &'a mut crate::plugin_windows::Windows,
    /// What the preview shows of the picture.
    seen: crate::window_overlay::Seen,
    /// A clip's chain: its start, and where its effects reach the framed picture.
    start: Time,
    framed_from: usize,
}

/// Name proposed for a preset made of `chain`: its effects, one after the other.
fn preset_suggestion(registry: &Registry, chain: &[PluginRef]) -> String {
    chain.iter().filter_map(|r| registry.info(&r.plugin)).map(name_of).collect::<Vec<_>>().join(" + ")
}

/// Effect chain: add, enable, order, delete, settings.
#[allow(clippy::too_many_arguments)]
fn fx_chain(ui: &mut egui::Ui, registry: &Registry, chain: &mut Vec<PluginRef>, kind: ChainKind, t: Time, rate: FrameRate, salt: &str, mut tools: ChainTools) -> bool {
    let video = matches!(kind, ChainKind::Video);
    let mut changed = false;
    let infos: Vec<&'static PluginInfo> = match kind {
        ChainKind::Video => registry.video_fx.iter().map(|f| f.info()).filter(|i| !rveg_video::fx::retired(i.id)).collect(),
        ChainKind::Audio => registry.audio_fx.iter().map(|f| f.info()).collect(),
    };
    let mut action: Option<(usize, i32)> = None; // (index, -1 up / +1 down / 0 delete)
    for (i, fx) in chain.iter_mut().enumerate() {
        let Some(info) = registry.info(&fx.plugin) else {
            match crate::plugins_ui::absent(ui, fx) {
                crate::plugins_ui::Do::Nothing => {}
                crate::plugins_ui::Do::Remove => action = Some((i, 0)),
                crate::plugins_ui::Do::Replace(by) => tools.windows.swap = Some((fx.plugin.clone(), rveg_engine::plugins::called(fx).to_owned(), by)),
            }
            continue;
        };
        ui.push_id((salt, i), |ui| {
            // Each effect folds away (its settings), as in the other editors' effect controls.
            let open_id = ui.make_persistent_id("open");
            let was_open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(true);
            let mut open = was_open;
            theme::heading(ui, false, |ui| {
                open ^= theme::tool(ui, if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT }, tr!("Click to fold or unfold")).clicked();
                changed |= ui.checkbox(&mut fx.enabled, "").on_hover_text(tr!("Enable / bypass")).changed();
                let text = theme::strong(name_of(info));
                let name = theme::heading_name(ui, if fx.enabled { text } else { text.color(theme::FAINT) }, 4);
                open ^= name.clicked();
                name.on_hover_text(tr!("Right-click: copy it, save it as a preset")).context_menu(|ui| {
                    if ui.button(tr!("Copy this effect")).clicked() {
                        *tools.clipboard = vec![fx.clone()];
                        *tools.status = tr!("“{name}” copied: Paste adds it to another chain", name = name_of(info));
                        ui.close();
                    }
                    ui.menu_button(tr!("Save as preset…"), |ui| {
                        tools.library.save_menu(ui, std::slice::from_ref(fx), name_of(info), tools.status);
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::tool(ui, icons::CLOSE, tr!("Remove")).clicked() {
                        action = Some((i, 0));
                    }
                    if theme::tool(ui, icons::ARROW_DOWN, tr!("Later in the chain")).clicked() {
                        action = Some((i, 1));
                    }
                    if theme::tool(ui, icons::ARROW_UP, tr!("Earlier in the chain")).clicked() {
                        action = Some((i, -1));
                    }
                    if theme::tool_if(ui, !untouched(fx, info) || !fx.attach.is_empty(), icons::RESET, false, tr!("Back to the default settings")).clicked() {
                        reset(fx, info);
                        fx.attach.clear();
                        changed = true;
                    }
                });
            });
            if open != was_open {
                ui.data_mut(|d| d.insert_temp(open_id, open));
            }
            if open {
                // The shapes of a mask come first: it is what it is for.
                let owned = video && registry.video_fx(&fx.plugin).is_some_and(|f| f.owns_mask());
                if owned {
                    changed |= mask_ui(ui, &mut tools, fx, i, t, rate, true);
                }
                if video && fx.plugin == flare::ID {
                    if theme::main_button(ui, true, &icons::with(icons::FLARE, tr!("Edit in Open Flare"))).on_hover_text(tr!("Its library, its elements one by one, and all their settings")).clicked() {
                        *tools.flare = Some(i);
                    }
                    ui.add_space(3.0);
                } else if video && fx.plugin == flare::FORMER && ui.button(icons::with(icons::FLARE, tr!("Turn into an Open Flare"))).on_hover_text(tr!("The new flares: many kinds, and elements to change one by one. Its light, its brightness and its color are kept")).clicked() {
                    fx.plugin = flare::ID.to_owned();
                    fx.params = flare::from_former(&fx.params);
                    *tools.flare = Some(i);
                    changed = true;
                }
                // Its settings are now those of another effect.
                let info = registry.info(&fx.plugin).unwrap_or(info);
                if video {
                    let dropper = Eyedropper { pick: &mut *tools.pick, target: tools.target, index: i };
                    changed |= params_ui_with(ui, info, &[rveg_video::fx::MIX], &mut fx.params, t, Moves::All(rate), Some(dropper));
                    if let Some(host) = crate::crosses::host(tools.target) {
                        changed |= crate::crosses::points_ui(ui, tools.crosses, host, i, info, fx);
                    }
                    if !owned {
                        changed |= mask_ui(ui, &mut tools, fx, i, t, rate, false);
                    }
                } else if rveg_plugins::is_plugin(info.id) {
                    crate::plugins_ui::window_button(ui, tools.windows, tools.target, i, info.id);
                    changed |= crate::plugins_ui::settings(ui, info, fx, t, rate, |ui, part, specs, values, t, rate| specs_ui(ui, (info.id, part), specs, values, t, Moves::All(rate), &mut None));
                } else if !info.params.is_empty() {
                    changed |= params_ui_with(ui, info, &[], &mut fx.params, t, Moves::All(rate), None);
                }
                ui.add_space(4.0);
            }
        });
    }
    if let Some((i, a)) = action {
        // The adjusted mask's effect moves or goes away.
        if tools.mask.is_some_and(|m| m.0 == tools.target) {
            *tools.mask = None;
        }
        match a {
            0 => {
                chain.remove(i);
            }
            -1 if i > 0 => chain.swap(i, i - 1),
            1 if i + 1 < chain.len() => chain.swap(i, i + 1),
            _ => {}
        }
        changed = true;
    }
    ui.add_space(3.0);
    let empty = chain.is_empty();
    let row = |ui: &mut egui::Ui| {
        ui.menu_button(icons::with(icons::PLUS, tr!("Add effect")), |ui| {
            // By category: all of them in one list would not fit on the screen.
            let mut categories: Vec<&'static str> = Vec::new();
            for info in &infos {
                if !categories.contains(&info.category) {
                    categories.push(info.category);
                }
            }
            for category in categories {
                ui.menu_button(i18n::tr(category), |ui| {
                    for info in infos.iter().copied().filter(|i| i.category == category) {
                        if ui.button(i18n::tr(info.name)).clicked() {
                            if info.id == flare::ID {
                                chain.push(rveg_video::fx::ready_plugin(info));
                                *tools.flare = Some(chain.len() - 1);
                            } else {
                                chain.push(PluginRef::with_defaults(info));
                            }
                            // A chroma key starts with its eyedropper, so do the color to keep or to change.
                            if let Some((pick, text)) = crate::fx_library::key_pick(tools.target, chain, chain.len() - 1, i18n::tr(info.name))
                            {
                                *tools.pick = Some(pick);
                                *tools.status = text;
                            }
                            changed = true;
                            ui.close();
                        }
                    }
                });
            }
            if !video && let Some(plugin) = crate::plugins_ui::add_menu(ui) {
                chain.push(plugin);
                tools.windows.open(tools.target, chain.len() - 1);
                changed = true;
            }
        });
        let n = chain.len();
        // Nothing to copy nor to save yet.
        if n > 0 && ui.button(tr!("Copy")).on_hover_text(if video { tr!("Copies these effects with their settings, to paste them on other clips, tracks or the output") } else { tr!("Copies these effects with their settings, to paste them on other clips, tracks or the master bus") }).clicked() {
            *tools.clipboard = chain.clone();
            *tools.status = trn!("{n} effect copied", "{n} effects copied", n);
        }
        let copied = tools.clipboard.len();
        if copied > 0 && ui.button(tr!("Paste")).on_hover_text(trn!("Adds the {n} copied effect at the end of this chain", "Adds the {n} copied effects at the end of this chain", copied)).clicked() {
            chain.extend(tools.clipboard.iter().cloned());
            changed = true;
        }
        if n == 0 {
            return;
        }
        let save = ui.button(tr!("Save as preset…")).on_hover_text(if video { tr!("All these effects, in this order and with these settings, become a tile of the Video FX library") } else { tr!("All these effects, in this order and with these settings, join your presets in the Audio FX library") });
        egui::Popup::menu(&save).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            tools.library.save_menu(ui, chain, &preset_suggestion(registry, chain), tools.status);
        });
    };
    if empty {
        theme::empty(ui, icons::WAND, if video { tr!("No effect yet: choose one from the list, or in the “Video FX” tab, which shows what each one does.") } else { tr!("No effect yet: choose one from the list, or in the “Audio FX” tab, where you can listen to each one.") });
        ui.add_space(4.0);
        ui.vertical_centered(row);
    } else {
        theme::flow(ui, row);
    }
    changed
}

/// The mask of effect `i`: a folding section (open once it has windows), whose windows are
/// adjusted in the preview after one is chosen. `owned`: the shapes of the Mask effect, which is
/// nothing without them, always unfolded.
fn mask_ui(ui: &mut egui::Ui, tools: &mut ChainTools, fx: &mut PluginRef, i: usize, t: Time, rate: FrameRate, owned: bool) -> bool {
    let n = fx.mask.iter().filter(|w| w.enabled).count();
    let title = if n == 0 { tr!("Mask").to_owned() } else { trn!("Mask · {n} window", "Mask · {n} windows", n) };
    let target = tools.target;
    let active = tools.mask.is_some_and(|m| m.0 == target && m.1 == i);
    let mut changed = false;
    if owned || theme::subfold(ui, ("mask", target, i, n > 0), &title, n > 0) {
        if !owned {
            ui.label(theme::note(tr!("The effect shows only inside the windows, or outside when inverted. Blur a face, brighten a sky, follow an object with tracking.")));
        } else if fx.mask.is_empty() {
            ui.label(theme::note(tr!("No shape yet: the whole picture shows. Choose one, or draw it in the preview.")));
        }
        let mut selected = if active { tools.mask.map(|m| m.2) } else { None };
        let before = selected;
        // Once framed, the picture is the frame.
        let seen = if i < tools.framed_from { tools.seen } else { crate::window_overlay::Seen::ALL };
        let mut cx = crate::layers_ui::WindowsCx { selected: &mut selected, first_by_default: active, start: tools.start, effect: true, cut: owned, seen, drawing: &mut *tools.drawing, crosses: &mut *tools.crosses, cutouts: &mut *tools.cutouts, media: tools.media, goal: crate::masks::Goal::Effect(target, i) };
        changed = crate::layers_ui::windows_list(ui, &mut cx, &mut fx.mask, t, rate).is_some();
        if selected != before {
            *tools.mask = match selected {
                Some(w) => Some((target, i, w)),
                None if !fx.mask.is_empty() => Some((target, i, 0)),
                None => None,
            };
        }
    }
    changed
}

/// Length and curve of a fade (`audio`, `fade_in`: which one). While it is zero, it shows
/// the curve it will take ([`Fade::curve_or_default`], as in Vegas).
fn fade_ui(ui: &mut egui::Ui, label: &str, fade: &mut Fade, max: Time, salt: &str, (audio, fade_in): (bool, bool)) -> bool {
    let mut changed = false;
    let mut curve = fade.curve_or_default(audio, fade_in);
    theme::name(ui, label);
    ui.horizontal(|ui| {
        let mut s = fade.length.seconds();
        if ui.add(egui::DragValue::new(&mut s).range(0.0..=max.seconds()).speed(0.01).suffix(" s").fixed_decimals(2)).changed() {
            fade.length = Time::from_seconds(s);
            fade.curve = curve;
            changed = true;
        }
        if curve_combo(ui, &mut curve, salt) {
            fade.curve = curve;
            changed = true;
        }
    });
    ui.end_row();
    changed
}

fn curve_combo(ui: &mut egui::Ui, curve: &mut Curve, salt: &str) -> bool {
    let mut changed = false;
    theme::combo(salt).width(90.0).selected_text(curve.label()).show_ui(ui, |ui| {
        for c in Curve::ALL {
            changed |= ui.selectable_value(curve, c, c.label()).changed();
        }
    });
    changed
}

/// The transitions, grouped as in the library, after a first choice without a plug-in (`none`:
/// "Crossfade", "Plain fade"…), which stands for the crossfade. Returns the choice made, `Some(None)`
/// for the first one.
fn transition_choice(ui: &mut egui::Ui, registry: &Registry, salt: &str, current: Option<&PluginRef>, none: &str) -> Option<Option<PluginRef>> {
    let text = current.map_or(none, |r| registry.info(&r.plugin).map_or("?", |i| i18n::tr(i.name)));
    transition_choice_among(ui, registry, salt, text, Some(current), none)
}

/// [`transition_choice`] that shows `text`; `current` is `None` when there are several.
fn transition_choice_among(ui: &mut egui::Ui, registry: &Registry, salt: &str, text: &str, current: Option<Option<&PluginRef>>, none: &str) -> Option<Option<PluginRef>> {
    let mut choice = None;
    theme::combo(salt).selected_text(text).height(520.0).show_ui(ui, |ui| {
        let bare = matches!(current, Some(None));
        if ui.selectable_label(bare, none).clicked() && !bare {
            choice = Some(None);
        }
        let mut category = "";
        for t in registry.transitions.iter().filter(|t| t.info().id != CROSSFADE_ID) {
            let info = t.info();
            if info.category != category {
                category = info.category;
                ui.label(theme::note(i18n::tr(category)));
            }
            let selected = current.flatten().is_some_and(|r| r.plugin == info.id);
            if ui.selectable_label(selected, format!("   {}", i18n::tr(info.name))).clicked() && !selected {
                choice = Some(Some(PluginRef::with_defaults(info)));
            }
        }
    });
    choice
}

/// A point of a ready-made progress shape: where, progress, curve of the next segment.
type ShapePoint = (f32, f32, Curve);

/// Ready-made shapes of a transition's progress, beyond the six curves: the curve of the first
/// segment, then the points.
const SHAPES: [(&str, Curve, &[ShapePoint]); 3] = [
    (n_("Strong ease"), Curve::Slow, &[(0.5, 0.5, Curve::Fast)]),
    (n_("Pause in the middle"), Curve::Smooth, &[(0.35, 0.5, Curve::Linear), (0.65, 0.5, Curve::Smooth)]),
    (n_("Back and forth"), Curve::Smooth, &[(0.4, 0.7, Curve::Smooth), (0.6, 0.35, Curve::Smooth)]),
];

/// Shape of a transition's progress: one of the six curves, or a ready-made shape with points.
fn progress_combo(ui: &mut egui::Ui, curve: &mut Curve, keys: &mut Vec<ProgressKey>) -> bool {
    let shape = SHAPES.iter().find(|(_, first, points)| *curve == *first && keys.len() == points.len() && keys.iter().zip(points.iter()).all(|(k, p)| (k.at, k.progress, k.curve) == *p));
    let text = match (keys.is_empty(), shape) {
        (true, _) => curve.label(),
        (false, Some((name, _, _))) => i18n::tr(name),
        (false, None) => tr!("Custom"),
    };
    let mut changed = false;
    theme::combo("progression").width(150.0).selected_text(text).show_ui(ui, |ui| {
        for c in Curve::ALL {
            if ui.selectable_label(keys.is_empty() && *curve == c, c.label()).clicked() {
                *curve = c;
                keys.clear();
                changed = true;
            }
        }
        ui.separator();
        for (name, first, points) in SHAPES {
            let selected = shape.is_some_and(|s| s.0 == name);
            if ui.selectable_label(selected, i18n::tr(name)).clicked() {
                *curve = first;
                *keys = points.iter().map(|&(at, progress, c)| ProgressKey::new(at, progress, c)).collect();
                changed = true;
            }
        }
    });
    changed
}

/// Graph of a transition's progress, from 0 % at the start of the overlap to 100 % at its end:
/// drag its points, double-click to add one, right-click one for the curve that follows it or to
/// remove it.
fn progress_graph(ui: &mut egui::Ui, curve: &mut Curve, keys: &mut Vec<ProgressKey>) -> bool {
    use egui::{Pos2, Sense, Stroke, pos2, vec2};
    let mut changed = false;
    let width = ui.available_width().clamp(160.0, 380.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 86.0), Sense::click_and_drag());
    let inner = rect.shrink2(vec2(9.0, 9.0));
    let screen = |x: f32, y: f32| pos2(inner.left() + x * inner.width(), inner.bottom() - y * inner.height());
    let graph = |p: Pos2| ((p.x - inner.left()) / inner.width(), (inner.bottom() - p.y) / inner.height());
    // Points: the start, the keys, the end (only the keys move).
    let points = |keys: &[ProgressKey]| -> Vec<(f32, f32)> { std::iter::once((0.0, 0.0)).chain(keys.iter().map(|k| (k.at, k.progress))).chain(std::iter::once((1.0, 1.0))).collect() };
    let hit = |keys: &[ProgressKey], p: Pos2| points(keys).iter().position(|&(x, y)| screen(x, y).distance(p) <= 7.0);
    let (drag_id, menu_id) = (resp.id.with("point"), resp.id.with("menu"));
    crate::grip::point(&resp);
    // The point held, and how far beside the mouse.
    if resp.drag_started() {
        let from = ui.input(|i| i.pointer.press_origin());
        let grabbed = from.and_then(|p| Some((hit(keys, p).filter(|i| (1..=keys.len()).contains(i))?, p))).map(|(i, p)| (i, screen(keys[i - 1].at, keys[i - 1].progress) - p));
        ui.data_mut(|d| d.insert_temp(drag_id, grabbed));
    }
    let dragged: Option<(usize, egui::Vec2)> = ui.data(|d| d.get_temp(drag_id)).flatten();
    if let (true, Some((i, beside)), Some(p)) = (resp.dragged(), dragged, resp.interact_pointer_pos()) {
        let pts = points(keys);
        let (x, y) = graph(p + beside);
        let (lo, hi) = (pts[i - 1].0 + 0.01, pts[i + 1].0 - 0.01);
        let k = &mut keys[i - 1];
        (k.at, k.progress) = (x.clamp(lo, hi.max(lo)), y.clamp(0.0, 1.0));
        changed = true;
    }
    if resp.drag_stopped() {
        ui.data_mut(|d| d.insert_temp::<Option<(usize, egui::Vec2)>>(drag_id, None));
    }
    if let (true, Some(p)) = (resp.double_clicked(), resp.interact_pointer_pos()) {
        let x = graph(p).0;
        if hit(keys, p).is_none() && (0.02..=0.98).contains(&x) {
            let i = keys.partition_point(|k| k.at < x);
            // The new segment keeps the shape of the one it splits.
            let c = if i == 0 { *curve } else { keys[i - 1].curve };
            keys.insert(i, ProgressKey::new(x, progress_at(*curve, keys, x as f64), c));
            changed = true;
        }
    }
    if resp.secondary_clicked() {
        let target = resp.interact_pointer_pos().and_then(|p| hit(keys, p)).filter(|i| *i <= keys.len());
        ui.data_mut(|d| d.insert_temp(menu_id, target));
    }
    resp.context_menu(|ui| {
        let Some(i) = ui.data(|d| d.get_temp::<Option<usize>>(menu_id)).flatten() else {
            ui.label(tr!("Double-click the curve to add a point"));
            return;
        };
        ui.weak(tr!("Curve that follows this point"));
        let current = if i == 0 { *curve } else { keys[i - 1].curve };
        for c in Curve::ALL {
            if ui.selectable_label(c == current, c.label()).clicked() {
                if i == 0 {
                    *curve = c;
                } else {
                    keys[i - 1].curve = c;
                }
                changed = true;
                ui.close();
            }
        }
        if i >= 1 {
            ui.separator();
            if ui.button(tr!("Delete point")).clicked() {
                keys.remove(i - 1);
                changed = true;
                ui.close();
            }
        }
    });

    // Drawing: grid, the progress, its points.
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, theme::ROUND, theme::FIELD);
    for k in 1..4 {
        let u = k as f32 / 4.0;
        painter.hline(inner.x_range(), screen(0.0, u).y, Stroke::new(1.0, Color32::from_white_alpha(14)));
        painter.vline(screen(u, 0.0).x, inner.y_range(), Stroke::new(1.0, Color32::from_white_alpha(14)));
    }
    painter.rect_stroke(inner, 0.0, Stroke::new(1.0, Color32::from_white_alpha(30)), egui::StrokeKind::Middle);
    let line: Vec<Pos2> = (0..=120).map(|k| k as f32 / 120.0).map(|x| screen(x, progress_at(*curve, keys, x as f64))).collect();
    painter.add(egui::Shape::line(line, Stroke::new(2.0, theme::MARK)));
    let hovered = resp.hover_pos().and_then(|p| hit(keys, p));
    for (i, (x, y)) in points(keys).into_iter().enumerate() {
        let fixed = i == 0 || i == keys.len() + 1;
        let hot = hovered == Some(i) || dragged.is_some_and(|d| d.0 == i);
        let r = egui::Rect::from_center_size(screen(x, y), vec2(if hot { 9.0 } else { 7.0 }, if hot { 9.0 } else { 7.0 }));
        let fill = if fixed { theme::DIM } else if hot { theme::BRIGHT } else { theme::MARK };
        painter.rect_filled(r, 1.0, fill);
        painter.rect_stroke(r, 1.0, Stroke::new(1.0, Color32::BLACK), egui::StrokeKind::Outside);
    }
    if hovered.is_some_and(|i| (1..=keys.len()).contains(&i)) || dragged.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    let resp = resp.on_hover_text(tr!("Progress of the transition over the overlap. Drag a point; double-click: add one; right-click: its curve, or delete it"));
    if let Some(p) = resp.hover_pos() {
        // The progress under the mouse, as a percentage.
        let x = graph(p).0.clamp(0.0, 1.0);
        let text = tr!("{value}%", value = format!("{:.0}", progress_at(*curve, keys, x as f64) * 100.0));
        painter.text(rect.right_top() + vec2(-6.0, 4.0), egui::Align2::RIGHT_TOP, text, theme::font(theme::TINY), theme::DIM);
    }
    changed
}

/// The resampling modes, with what each one does (shown on hover).
pub(crate) const RESAMPLES: [(Resample, &str); 4] = [
    (Resample::Nearest, n_("The frame that covers each instant: always sharp, choppy in slow motion")),
    (Resample::Blend, n_("A blend of the two nearest frames: smoother, but with double images")),
    (Resample::OpticalFlow, n_("Smooth slow motion: where the clip has too few frames of its own for the project, the missing ones are made by following the motion. Everywhere else, only its own frames. Slower to compute")),
    (Resample::Ai, n_("The same, with the missing frames made by AI: sharper, truer when things move fast. Much slower to compute: playback shows the optical flow, the frame at rest, the RAM preview and the export show the AI")),
];

/// Name of a resampling mode.
pub(crate) fn resample_name(mode: Resample) -> &'static str {
    match mode {
        Resample::Nearest => tr!("Disabled (sharp frames)"),
        Resample::Blend => tr!("Frame blending"),
        Resample::OpticalFlow => tr!("Optical flow (smooth slow motion)"),
        Resample::Ai => tr!("AI (sharpest slow motion)"),
    }
}

/// What a sound does at another speed than its own, with what it means (shown on hover). `None`:
/// it does not take the speed of its picture.
const SOUND_SPEEDS: [(Option<Pitch>, &str); 3] = [
    (Some(Pitch::Kept), n_("Faster or slower, the pitch stays the same: a voice stays the same voice")),
    (Some(Pitch::Tape), n_("The pitch goes down and up with the speed, like a tape or a record")),
    (None, n_("The sound does not take the speed of its picture: it plays normally, no longer in sync with it")),
];

fn sound_speed_name(mode: Option<Pitch>) -> &'static str {
    match mode {
        Some(Pitch::Kept) => tr!("Same pitch"),
        Some(Pitch::Tape) => tr!("Like a tape"),
        None => tr!("Normal speed"),
    }
}

/// How the sounds `ids` go with the speed (`None` inside: not with that of their picture);
/// `None`: they differ, or there are none.
fn sound_speed_of(p: &rveg_engine::Project, ids: &[rveg_engine::Id]) -> Option<Option<Pitch>> {
    let mut modes = ids.iter().filter_map(|id| edit::audio_event(p, *id)).map(|e| (e.follows || edit::linked_picture(p, e).is_none()).then_some(e.pitch));
    let first = modes.next()?;
    modes.all(|m| m == first).then_some(first)
}

fn set_sound_speed(p: &mut rveg_engine::Project, ids: &[rveg_engine::Id], mode: Option<Pitch>) {
    for id in ids {
        if let (Some(pitch), Some(e)) = (mode, edit::audio_event_mut(p, *id)) {
            e.pitch = pitch;
        }
        edit::set_follows(p, *id, mode.is_some());
    }
}

/// The choice of [`SOUND_SPEEDS`], as a setting. `linked`: the sound of a picture. Returns the new
/// choice.
fn sound_speed_row(ui: &mut egui::Ui, current: Option<Option<Pitch>>, linked: bool) -> Option<Option<Pitch>> {
    let mut chosen = None;
    theme::name(ui, tr!("Sound")).on_hover_text(tr!("What is heard when the clip is slowed down, sped up, stopped or reversed"));
    theme::combo("sound speed").selected_text(current.map_or("…", sound_speed_name)).show_ui(ui, |ui| {
        for (mode, hint) in SOUND_SPEEDS.into_iter().filter(|(mode, _)| linked || mode.is_some()) {
            if ui.selectable_label(current == Some(mode), sound_speed_name(mode)).on_hover_text(i18n::tr(hint)).clicked() {
                chosen = Some(mode);
            }
        }
    });
    ui.end_row();
    chosen
}

/// The same choice in the menu of the clips `ids`, for their sounds. `true`: done.
pub(crate) fn sound_speed_menu(ui: &mut egui::Ui, st: &mut State, ids: &[rveg_engine::Id]) -> bool {
    let p = &st.doc.project;
    let mut sounds: Vec<_> = ids.iter().flat_map(|id| if edit::audio_event(p, *id).is_some() { vec![*id] } else { edit::linked_sounds(p, *id) }).collect();
    sounds.sort();
    sounds.dedup();
    if sounds.is_empty() {
        return false;
    }
    let linked = sounds.iter().filter_map(|id| edit::audio_event(p, *id)).any(|e| edit::linked_picture(p, e).is_some());
    let current = sound_speed_of(p, &sounds);
    let mut chosen = None;
    ui.menu_button(tr!("Sound at another speed"), |ui| {
        for (mode, hint) in SOUND_SPEEDS.into_iter().filter(|(mode, _)| linked || mode.is_some()) {
            if ui.radio(current == Some(mode), sound_speed_name(mode)).on_hover_text(i18n::tr(hint)).clicked() {
                chosen = Some(mode);
            }
        }
    });
    let Some(mode) = chosen else { return false };
    st.doc.edit(n_("Sound at another speed"), |p| set_sound_speed(p, &sounds, mode));
    true
}

/// The option of the trims ([`State::trim`]), in the Edit menu, under the velocity points and in the
/// Pan/Crop panel.
pub(crate) fn points_follow_box(ui: &mut egui::Ui, text: &str, on: &mut bool) {
    ui.checkbox(on, text)
        .on_hover_text(tr!("When a clip is trimmed, the points of its speed and of its Pan/Crop move with the edge and keep their spacing. Otherwise, they stay on the same pictures, and those outside the clip are hidden. What is laid on the beat stays on the beat."));
}

/// What gives the ramps of an earlier version the curves of this one: its name, and what it does.
pub(crate) const TRUE_CURVES: (&str, &str) = (n_("True speed curves"), n_("This clip comes from an earlier version or from another program: above 100%, its ramps do not have the shape their curve says. This gives it to them. What comes after a ramp may shift by a few frames."));

/// The velocity envelope of a clip: made in one click, then point by point. `sound`: the pitch of
/// an audio clip; `follow`: [`points_follow_box`].
fn velocity_editor(ui: &mut egui::Ui, velocity: &mut Option<Envelope<f64>>, sound: Option<&mut Pitch>, follow: &mut bool, local: Time, rate: rveg_core::FrameRate) -> Changed {
    let mut changed = None;
    let Some(env) = velocity else {
        ui.label(theme::note(match sound {
            None => tr!("Speed up, slow down, freeze or reverse time in the event (−100% to 1000%)."),
            Some(_) => tr!("Speed up, slow down, stop or reverse the sound (−100% to 1000%)."),
        }));
        theme::flow(ui, |ui| {
            if ui.button(tr!("Add envelope")).clicked() {
                *velocity = Some(edit::normal_speed());
                changed = Some(n_("Velocity envelope"));
            }
            if ui.button(tr!("Ramp 100 → 25%")).clicked() {
                *velocity = Some(edit::smoothed(&Envelope::ramp(local, 1.0, local + Time::from_seconds(0.5), 0.25, Curve::Smooth)));
                changed = Some(n_("Velocity envelope"));
            }
            match sound {
                None => {
                    if ui.button(tr!("Freeze frame")).clicked() {
                        *velocity = Some(Envelope::constant(1.0).key(local, 1.0, Curve::Hold).key(local + rate.frame_duration(), 0.0, Curve::Smooth).even());
                        changed = Some(n_("Velocity envelope"));
                    }
                }
                Some(pitch) => {
                    if ui.button(tr!("Record stop")).on_hover_text(tr!("From the cursor, the sound slows down until it stops, its pitch with it")).clicked() {
                        *velocity = Some(Envelope::ramp(local, 1.0, local + Time::from_seconds(0.9), 0.0, Curve::Linear).even());
                        *pitch = Pitch::Tape;
                        changed = Some(n_("Record stop"));
                    }
                }
            }
        });
        return changed;
    };
    ui.label(theme::note(tr!("On the timeline: double-click the green line to add a point, drag a point to adjust it, right-click a point for its curve.")));
    let mut remove = None;
    // A ramp on the beat has dozens of points: the list then waits to be asked for.
    let n = env.keys().len();
    let list = n <= 8 || theme::subfold(ui, "velocity points", &trn!("{n} point", "{n} points", n), false);
    list.then(|| egui::Grid::new("velocite").num_columns(4).spacing([6.0, 4.0]).show(ui, |ui| {
        let keys: Vec<Keyframe<f64>> = env.keys().to_vec();
        for (i, k) in keys.iter().enumerate() {
            ui.label(RichText::new(rate.timecode(k.time)).monospace().color(theme::DIM));
            let mut pct = k.value * 100.0;
            if ui.add(egui::DragValue::new(&mut pct).range(-100.0..=1000.0).speed(1.0).suffix(i18n::trc("unit suffix", "%")).fixed_decimals(0)).changed() {
                edit::move_speed_point(env, i, k.time, pct / 100.0);
                changed = Some(n_("Velocity"));
            }
            let mut c = k.curve;
            if curve_combo(ui, &mut c, &format!("courbe_v{i}")) {
                edit::set_speed_curve(env, i, c);
                changed = Some(n_("Velocity"));
            }
            if keys.len() > 1 && theme::tool(ui, icons::CLOSE, tr!("Remove")).clicked() {
                remove = Some(i);
            }
            ui.end_row();
        }
    }));
    if let Some(i) = remove {
        env.remove(i);
        changed = Some(n_("Velocity"));
    }
    theme::flow(ui, |ui| {
        if ui.button(icons::with(icons::KEY, tr!("Point at cursor"))).clicked() {
            edit::add_speed_point(env, local);
            changed = Some(n_("Velocity"));
        }
        if rveg_core::looks_uneven(env) && ui.button(i18n::tr(TRUE_CURVES.0)).on_hover_text(i18n::tr(TRUE_CURVES.1)).clicked() {
            *env = env.clone().even();
            changed = Some(TRUE_CURVES.0);
        }
        let smooth = edit::smoothed(env);
        if edit::is_rough(env) && ui.button(tr!("Smooth")).on_hover_text(tr!("Every point takes the smooth curve: the speed changes without a jolt. Freezes stay as they are.")).clicked() {
            *env = smooth;
            changed = Some(n_("Smooth the speed curve"));
        }
        if ui.button(tr!("Remove envelope")).clicked() {
            changed = Some(n_("Remove velocity"));
        }
    });
    points_follow_box(ui, tr!("Velocity and Pan/Crop points follow the clip's edges"), follow);
    if changed == Some(n_("Remove velocity")) {
        *velocity = None;
    }
    changed
}

/// The playback rate of a clip, back to ×1 in one click. `true`: changed.
fn rate_editor(ui: &mut egui::Ui, playback_rate: &mut f64) -> bool {
    ui.horizontal(|ui| {
        let mut changed = ui
            .add(egui::DragValue::new(playback_rate).range(edit::MIN_RATE..=edit::MAX_RATE).speed(0.01).prefix("×").fixed_decimals(3))
            .on_hover_text(tr!("Ctrl+drag the right edge of the event to change the playback rate too"))
            .changed();
        if (*playback_rate - 1.0).abs() > 1e-9 && ui.small_button("×1").clicked() {
            *playback_rate = 1.0;
            changed = true;
        }
        changed
    })
    .inner
}

/// Why a clip that is off shows nothing of what is set here.
fn off_note(ui: &mut egui::Ui, st: &mut State, id: rveg_engine::Id) {
    if !edit::are_off(&st.doc.project, &[id]) {
        return;
    }
    ui.horizontal(|ui| {
        ui.label(theme::warning(tr!("This clip is off")));
        if ui.button(icons::with(icons::POWER, tr!("Turn back on"))).clicked() {
            st.turn_clips(&[id]);
        }
    });
    ui.add_space(4.0);
}

fn video_event(ui: &mut egui::Ui, st: &mut State, id: rveg_engine::Id) -> Changed {
    let rt = st.rt.clone();
    let rate = st.doc.project.settings.frame_rate;
    let previous_overlap = overlap_of(&st.doc.project, id);
    let media_name = {
        let e = edit::video_event(&st.doc.project, id)?;
        st.doc.project.media_item(e.media).map_or("?".into(), |m| m.name.clone())
    };
    let mut changed: Changed = None;
    let mut open_pancrop = false;
    let cursor = st.cursor;
    let transition_length = st.library.length();
    let (beat, music) = (crate::rhythm::has_beat(&st.doc.project), crate::rhythm::music_name(st));
    // The sounds of this picture, and what they do with its speed.
    let linked = edit::linked_sounds(&st.doc.project, id);
    let sounds = (!linked.is_empty()).then(|| sound_speed_of(&st.doc.project, &linked));
    let crosses = crate::crosses::OfClip::new(&st.doc.project, id)?;
    // The frames per second of its media, if it is made of frames.
    let adjusts = edit::video_event(&st.doc.project, id).is_some_and(|e| st.doc.project.is_adjustment(e.media));
    let filmed = edit::video_event(&st.doc.project, id).filter(|_| !adjusts).map(|e| rt.shown(e)).filter(|v| !v.is_still() && !v.is_continuous()).map(|v| v.frame_rate());
    theme::title(ui, icons::FILM, &media_name, tr!("Video event"));
    off_note(ui, st, id);
    crate::takes_ui::section(ui, st, id);
    let e = edit::video_event_mut(&mut st.doc.project, id)?;
    let local = (cursor - e.start).max(Time::ZERO).min(e.length);

    if theme::fold(ui, "time", tr!("Time"), None, true) {
        grid(ui, "temps_v", |ui| {
            theme::name(ui, tr!("Start"));
            ui.label(rate.timecode(e.start));
            ui.end_row();
            theme::name(ui, tr!("Length"));
            ui.label(rate.timecode(e.length));
            ui.end_row();
            theme::name(ui, tr!("Playback rate"));
            if rate_editor(ui, &mut e.playback_rate) {
                changed = Some(n_("Playback rate"));
            }
            ui.end_row();
            theme::name(ui, tr!("Resample")).on_hover_text(tr!("What to show when the clip is slowed down or sped up, or its frame rate is not the project's: the frame that covers each instant (sharp), a blend of the two nearest (smoother, but with double images), or, where the clip lacks some, frames made by following the motion (optical flow) or by AI (sharper, slower to compute)"));
            ui.horizontal(|ui| {
                theme::combo("resample").selected_text(resample_name(e.resample)).show_ui(ui, |ui| {
                    for (mode, hint) in RESAMPLES {
                        if ui.selectable_value(&mut e.resample, mode, resample_name(mode)).on_hover_text(i18n::tr(hint)).changed() {
                            changed = Some(n_("Resample"));
                        }
                    }
                });
                // From which speed down frames are made, if this clip ever gets there.
                if let Some(own) = filmed.filter(|_| e.resample.makes_frames()) {
                    let (n, limit) = (crate::app::fps_label(own), format!("{:.0}", (100.0 * rate.fps() / own.fps()).max(1.0)));
                    let text = if e.lacks_frames(own.fps(), rate.fps()) { tr!("below {value}%", value = limit) } else { tr!("not needed here").to_owned() };
                    ui.label(theme::note(text)).on_hover_text(tr!("This clip has {n} frames per second. Below {value}% of its speed, that is too few for the project, and the missing ones are made. Above, only its own frames are shown.", n = n, value = limit));
                }
                // The AI does nothing here: said where it is asked for.
                if e.resample == Resample::Ai {
                    let trouble = if st.ai.frames.is_ready() { st.ai.frames.trouble() } else { Some(tr!("This copy of Rustyveg came without it.").into()) };
                    if let Some(why) = trouble {
                        ui.label(theme::note(tr!("without AI")).color(theme::WARN)).on_hover_text(tr!("The AI engine cannot make them, the optical flow does: {error}", error = why));
                    }
                }
            });
            ui.end_row();
            theme::name(ui, tr!("Loop"));
            if ui.checkbox(&mut e.loop_media, tr!("Loop media")).changed() {
                changed = Some(n_("Loop"));
            }
            ui.end_row();
        });
    }

    // ---- Velocity ----
    let velocity = e.velocity.as_ref().map(|v| trn!("{n} point", "{n} points", v.keys().len()));
    let mut sound = None;
    if theme::fold(ui, "velocity", &icons::with(icons::SPEED, tr!("Velocity")), velocity.as_deref(), true) {
        changed = velocity_editor(ui, &mut e.velocity, None, &mut st.points_follow, local, rate).or(changed);
        if let Some(current) = sounds.filter(|_| !e.at_own_speed()) {
            grid(ui, "velocity sound", |ui| sound = sound_speed_row(ui, current, true));
        }
    }
    let (mut ramp, mut own) = (None, None);
    if theme::fold(ui, "ramps", tr!("Speed ramps"), None, true) {
        own = crate::ramps::section(ui, &mut st.own_ramps, e.velocity.as_ref(), e.length);
        if own.is_some() {
            ui.label(theme::strong(tr!("Ready-made")));
        }
        // Slower than its own speed, and too slow for the project.
        let lacks = !adjusts && rveg_engine::repeats_frames(&rt, e, rate.fps());
        let (ask, c) = crate::rhythm::ramps_section(ui, &mut st.rhythm, id, (e.velocity.as_ref(), e.length), Some((&mut e.resample, lacks)), beat, &music);
        ramp = Some(ask);
        changed = c.or(changed);
    }

    // ---- Stabilization ----
    if theme::fold(ui, "stabilization", tr!("Stabilization"), None, true) {
        if let Some(c) = crate::stabilize_ui::section(ui, &mut st.stabilizing, e) {
            changed = Some(c);
        }
    }

    // ---- Pan/Crop ----
    if theme::fold(ui, "pan/crop", tr!("Pan/Crop"), None, true) {
        ui.horizontal(|ui| {
            if ui.button(tr!("Open Pan/Crop…")).clicked() {
                open_pancrop = true;
            }
            match &e.pan_crop {
                Some(pc) => {
                    ui.label(theme::note(trn!("{n} keyframe", "{n} keyframes", pc.frame.keys().len())));
                    if ui.small_button(tr!("Reset")).clicked() {
                        e.pan_crop = None;
                        changed = Some(n_("Pan/Crop"));
                    }
                }
                None => {
                    ui.label(theme::note(tr!("default")));
                }
            }
        });
    }

    // ---- Tracking ----
    if crate::crosses::fold(ui, &mut st.crosses, &crosses) {
        changed = crate::crosses::section(ui, (&mut st.crosses, &mut st.cutouts, &mut st.scene), &crosses, e).or(changed);
    }

    // ---- Compositing ----
    if theme::fold(ui, "compositing", tr!("Compositing"), None, true) {
        grid(ui, "compo_v", |ui| {
            theme::name(ui, tr!("Opacity"));
            if float_env(ui, &mut e.opacity, (0.0, 1.0, 0.0), "", local, rate) {
                changed = Some(n_("Opacity"));
            }
            ui.end_row();
            theme::name(ui, tr!("Blend mode")).on_hover_text(tr!("How the clip mixes with the tracks below it, before its track's own mode. Hover a mode to see it in the preview"));
            if blend_menu(ui, "blend_v", &mut e.blend, BlendTarget::Event(id), &mut st.blend_hover) {
                changed = Some(n_("Compositing mode"));
            }
            ui.end_row();
        });
    }

    // ---- Fades ----
    if theme::fold(ui, "fades", tr!("Fades"), None, true) {
        grid(ui, "fondus_v", |ui| {
            let max = e.length;
            if fade_ui(ui, i18n::trc("fade", "In"), &mut e.fade_in, max, "fi_v", (false, true)) || fade_ui(ui, i18n::trc("fade", "Out"), &mut e.fade_out, max, "fo_v", (false, false)) {
                changed = Some(n_("Fade"));
            }
            // A fade can play a transition, from nothing (the tracks below, or black) or to it.
            for fade_in in [true, false] {
                theme::name(ui, if fade_in { tr!("From black") } else { tr!("To black") })
                    .on_hover_text(tr!("Transition played by the fade, from or to the tracks below (black if there are none). Overlaps keep their own transition"));
                let salt = if fade_in { "tr_fi" } else { "tr_fo" };
                if let Some(choice) = transition_choice(ui, &rt.registry, salt, e.fade_transition(fade_in), tr!("Plain fade")) {
                    // A transition needs a fade to play in: one of the library's length (at most half
                    // the clip) if there is none.
                    let f = rate.frame_duration().0.max(1);
                    let room = Time(transition_length.0.min(e.length.0 / 2) / f * f);
                    let fade = if fade_in { &mut e.fade_in } else { &mut e.fade_out };
                    if choice.is_some() && fade.is_none() {
                        *fade = Fade::new(room, Fade::default_curve(false, fade_in));
                    }
                    *e.fade_transition_mut(fade_in) = choice;
                    changed = Some(n_("Fade"));
                }
                ui.end_row();
            }
        });
        for fade_in in [true, false] {
            let Some(tr) = e.fade_transition_mut(fade_in).as_mut() else { continue };
            let Some(info) = rt.registry.info(&tr.plugin) else { continue };
            let title = if fade_in { tr!("{name}, from black", name = i18n::tr(info.name)) } else { tr!("{name}, to black", name = i18n::tr(info.name)) };
            if theme::subfold(ui, ("fade transition", fade_in), &title, false) && ui.push_id(("fade settings", fade_in), |ui| plays_ui(ui, info, &mut tr.params, &mut st.flares, local, rate)).inner {
                changed = Some(n_("Fade"));
            }
        }
    }

    // ---- Transition ----
    let mut request: Option<TransitionRequest> = None;
    if let Some(overlap) = previous_overlap
        && theme::fold(ui, "transition", tr!("Transition (with the previous event)"), None, true)
    {
        let with = TransitionTools { registry: &rt.registry, library: &mut st.library, flares: &mut st.flares, status: &mut st.status, copied: st.transitions.copied.is_some() };
        request = transition_settings(ui, with, e, &overlap, local, rate, &mut changed);
    }

    // ---- Effects ----
    let open_fx = fx_section(ui, "event effects", tr!("Event FX"), &rt.registry, &e.fx);
    if let Some(mode) = sound {
        set_sound_speed(&mut st.doc.project, &linked, mode);
        changed = Some(n_("Sound at another speed"));
    }
    if let Some(c) = ramp.and_then(|ask| crate::rhythm::ramps_done(st, id, ask)) {
        changed = Some(c);
    }
    if let Some(c) = own.and_then(|ask| crate::ramps::done(st, id, ask)) {
        changed = Some(c);
    }
    if open_pancrop {
        st.pancrop = Some(id);
        st.show_tab(Tab::PanCrop);
    }
    if open_fx {
        st.fx_target = Some(FxTarget::Event(id));
        st.show_tab(Tab::Fx);
    }
    if let Some(overlap) = previous_overlap {
        changed = transition_done(ui, st, &overlap, request).or(changed);
    }
    changed
}

/// The settings of a transition, after the flare it carries if it has one.
fn plays_ui(ui: &mut egui::Ui, info: &PluginInfo, values: &mut ParamValues, flares: &mut crate::flare_ui::Flares, t: Time, rate: FrameRate) -> bool {
    let chosen = info.id == rveg_video::transition::FLARE_ID && crate::flare_ui::carried_ui(ui, flares, values, info.params);
    params_ui(ui, info, values, t, rate) || chosen
}

/// Asked from the transition settings, done once the event is no longer borrowed.
enum TransitionRequest {
    /// New length of the overlap.
    Resize(Time),
    /// Play it.
    Preview,
    Copy,
    Paste,
    Remove,
}

/// What the transition settings use beside the event.
struct TransitionTools<'a> {
    registry: &'a Registry,
    library: &'a mut crate::library::Library,
    flares: &'a mut crate::flare_ui::Flares,
    status: &'a mut String,
    /// A transition was copied: it can be pasted.
    copied: bool,
}

/// The settings of the transition that `e` carries over `overlap`: which one, how long, its
/// progress, its own settings.
fn transition_settings(ui: &mut egui::Ui, with: TransitionTools, e: &mut VideoEvent, overlap: &Overlap, local: Time, rate: FrameRate, changed: &mut Changed) -> Option<TransitionRequest> {
    let TransitionTools { registry, library, flares, status, copied } = with;
    let mut request = None;
    theme::flow(ui, |ui| {
        // Grouped as in the library.
        if let Some(choice) = transition_choice(ui, registry, "transition", e.transition.as_ref(), tr!("Crossfade")) {
            e.transition = choice;
            *changed = Some(n_("Transition"));
        }
        if ui.button(icons::with(icons::PLAY, tr!("Preview"))).on_hover_text(tr!("Play the transition, with half a second before and after")).clicked() {
            request = Some(TransitionRequest::Preview);
        }
        if theme::tool(ui, icons::COPY, tr!("Copy transition")).clicked() {
            request = Some(TransitionRequest::Copy);
        }
        if theme::tool_if(ui, copied, icons::PASTE, false, tr!("Paste transition")).clicked() {
            request = Some(TransitionRequest::Paste);
        }
        if theme::tool(ui, icons::TRASH, tr!("Delete transition")).on_hover_text(tr!("Back to a cut, in the middle of the transition")).clicked() {
            request = Some(TransitionRequest::Remove);
        }
    });
    grid(ui, "transition_time", |ui| {
        theme::name(ui, tr!("Duration"));
        ui.horizontal(|ui| {
            let mut seconds = overlap.length().seconds();
            let frame = rate.frame_duration().seconds();
            let drag = egui::DragValue::new(&mut seconds).range(frame..=30.0).speed(0.01).suffix(" s").fixed_decimals(2);
            if ui.add(drag).on_hover_text(tr!("Both clips get longer or shorter around the middle of the transition, with their own pictures; the rest of the timeline does not move")).changed() {
                request = Some(TransitionRequest::Resize(Time::from_seconds(seconds)));
            }
            ui.label(theme::note(rate.timecode(overlap.length())));
        });
        ui.end_row();
        theme::name(ui, tr!("Progress"));
        if progress_combo(ui, &mut e.transition_curve, &mut e.transition_keys) {
            *changed = Some(n_("Transition"));
        }
        ui.end_row();
    });
    if progress_graph(ui, &mut e.transition_curve, &mut e.transition_keys) {
        *changed = Some(n_("Transition"));
    }
    if let Some(tr) = &mut e.transition {
        if let Some(info) = registry.info(&tr.plugin) {
            ui.horizontal(|ui| {
                // The presets of this transition: the library's, then the user's.
                ui.menu_button(tr!("Presets"), |ui| {
                    let builtin: Vec<_> = PRESETS.iter().filter(|p| p.transition == info.id).collect();
                    for preset in &builtin {
                        if ui.button(i18n::tr(preset.name)).clicked() {
                            let mut plugin = PluginRef::with_defaults(info);
                            for (id, value) in preset.values {
                                plugin.params.insert((*id).to_owned(), (*value).into());
                            }
                            *tr = plugin;
                            *changed = Some(n_("Transition"));
                            ui.close();
                        }
                    }
                    let mine: Vec<_> = library.presets.iter().filter(|u| u.transition.plugin == info.id).collect();
                    if !builtin.is_empty() && !mine.is_empty() {
                        ui.separator();
                    }
                    for preset in mine {
                        if ui.button(icons::with(icons::PENCIL, &preset.name)).clicked() {
                            *tr = preset.transition.clone();
                            *changed = Some(n_("Transition"));
                            ui.close();
                        }
                    }
                    if builtin.is_empty() && !library.presets.iter().any(|u| u.transition.plugin == info.id) {
                        ui.label(theme::note(tr!("No preset yet: set it up, then “Save as preset…”")));
                    }
                });
                // These settings become a tile of the library ("My presets").
                let saved = ui
                    .menu_button(tr!("Save as preset…"), |ui| library.save_menu(ui, tr, i18n::tr(info.name)))
                    .inner
                    .flatten();
                if let Some(name) = saved {
                    *status = tr!("Preset “{name}” saved in the Transitions library", name = name);
                }
                if theme::tool(ui, icons::RESET, tr!("Back to the default settings")).clicked() {
                    *tr = PluginRef::with_defaults(info);
                    *changed = Some(n_("Transition"));
                }
            });
            if plays_ui(ui, info, &mut tr.params, flares, local, rate) {
                *changed = Some(n_("Transition"));
            }
        }
    }
    request
}

/// Does what was asked from the settings of the transition of `overlap`.
fn transition_done(ui: &egui::Ui, st: &mut State, overlap: &Overlap, request: Option<TransitionRequest>) -> Changed {
    match request? {
        TransitionRequest::Resize(length) => {
            crate::transition_ui::set_length(st, &[*overlap], length);
            return Some(n_("Transition duration"));
        }
        TransitionRequest::Preview => crate::transition_ui::play(st, overlap.start, overlap.end),
        TransitionRequest::Copy => crate::transition_ui::copy(st, ui.ctx(), overlap),
        TransitionRequest::Paste => {
            st.pick_transitions(vec![overlap.incoming]);
            crate::transition_ui::paste(st);
        }
        TransitionRequest::Remove => crate::transition_ui::remove(st, &[*overlap]),
    }
    None
}

/// The transition picked on the timeline.
fn transition_ui(ui: &mut egui::Ui, st: &mut State, overlap: Overlap) -> Changed {
    let (rt, rate, cursor) = (st.rt.clone(), st.doc.project.settings.frame_rate, st.cursor);
    let media_name = |id: rveg_engine::Id| edit::video_event(&st.doc.project, id).and_then(|e| st.doc.project.media_item(e.media)).map_or("?", |m| m.name.as_str());
    let between = format!("“{}” → “{}”", media_name(overlap.outgoing), media_name(overlap.incoming));
    let e = edit::video_event_mut(&mut st.doc.project, overlap.incoming)?;
    theme::title(ui, icons::TRANSITION, crate::transition_ui::name_of(&rt.registry, e.transition.as_ref()), tr!("Transition"));
    theme::line(ui, theme::note(between));
    ui.add_space(4.0);
    let mut changed = None;
    let local = (cursor - e.start).max(Time::ZERO).min(e.length);
    let with = TransitionTools { registry: &rt.registry, library: &mut st.library, flares: &mut st.flares, status: &mut st.status, copied: st.transitions.copied.is_some() };
    let request = transition_settings(ui, with, e, &overlap, local, rate, &mut changed);
    transition_done(ui, st, &overlap, request).or(changed)
}

/// Several transitions picked on the timeline: what is chosen goes to all of them.
fn transitions_ui(ui: &mut egui::Ui, st: &mut State, picked: &[Overlap]) -> Changed {
    let rate = st.doc.project.settings.frame_rate;
    let mut changed = None;
    theme::title(ui, icons::TRANSITION, &trn!("{n} transition", "{n} transitions", picked.len()), "");
    ui.label(theme::note(tr!("What you choose here goes to all of them.")));
    ui.add_space(4.0);
    let of = |p: &rveg_engine::Project, o: &Overlap| edit::video_event(p, o.incoming).and_then(|e| e.transition.clone());
    let first = of(&st.doc.project, &picked[0]);
    let same = picked.iter().all(|o| of(&st.doc.project, o).map(|t| t.plugin) == first.as_ref().map(|t| t.plugin.clone()));
    let registry = st.rt.registry.clone();
    theme::flow(ui, |ui| {
        let choice = if same { transition_choice(ui, &registry, "transitions", first.as_ref(), tr!("Crossfade")) } else { transition_choice_among(ui, &registry, "transitions", tr!("Several"), None, tr!("Crossfade")) };
        if let Some(choice) = choice {
            for o in picked {
                if let Some(e) = edit::video_event_mut(&mut st.doc.project, o.incoming) {
                    e.transition = choice.clone();
                }
            }
            changed = Some(n_("Transition"));
        }
        if theme::tool_if(ui, st.transitions.copied.is_some(), icons::PASTE, false, tr!("Paste transition")).clicked() {
            crate::transition_ui::paste(st);
        }
        if theme::tool(ui, icons::TRASH, tr!("Delete transition")).clicked() {
            crate::transition_ui::remove(st, picked);
        }
        ui.menu_button(icons::with(icons::DICE, tr!("A different one for each")), |ui| {
            if crate::library::different_menu(ui, st) {
                ui.close();
            }
        });
    });
    grid(ui, "transitions_time", |ui| {
        theme::name(ui, tr!("Duration"));
        ui.horizontal(|ui| {
            let length = picked[0].length();
            let mut seconds = length.seconds();
            let drag = egui::DragValue::new(&mut seconds).range(rate.frame_duration().seconds()..=30.0).speed(0.01).suffix(" s").fixed_decimals(2);
            if ui.add(drag).on_hover_text(tr!("Both clips get longer or shorter around the middle of the transition, with their own pictures; the rest of the timeline does not move")).changed() {
                crate::transition_ui::set_length(st, picked, Time::from_seconds(seconds));
                changed = Some(n_("Transition duration"));
            }
            ui.label(theme::note(if picked.iter().all(|o| o.length() == length) { rate.timecode(length) } else { tr!("Several").to_owned() }));
        });
        ui.end_row();
    });
    changed
}

fn audio_event(ui: &mut egui::Ui, st: &mut State, id: rveg_engine::Id) -> Changed {
    let rate = st.doc.project.settings.frame_rate;
    let media_name = {
        let e = edit::audio_event(&st.doc.project, id)?;
        crate::clip_sounds::clip_name(&st.doc.project, &st.rt, e)
    };
    let mut changed = None;
    let registry = st.rt.registry.clone();
    let e = edit::audio_event(&st.doc.project, id)?;
    let (local, picture) = ((st.cursor - e.start).max(Time::ZERO).min(e.length), edit::linked_picture(&st.doc.project, e));
    let (mode, follows) = (sound_speed_of(&st.doc.project, &[id]), picture.filter(|_| e.follows));
    let has_pitch = match st.doc.project.media_item(e.media).map(|m| &m.source) {
        Some(MediaSource::AudioGenerator { generator }) => registry.info(&generator.plugin).is_some_and(|i| i.params.iter().any(|p| p.id == "pitch")),
        _ => false,
    };
    theme::title(ui, icons::SPEAKER, &media_name, tr!("Audio event"));
    off_note(ui, st, id);
    crate::takes_ui::section(ui, st, id);
    let e = edit::audio_event_mut(&mut st.doc.project, id)?;
    theme::section(ui, tr!("Settings"));
    grid(ui, "audio_ev", |ui| {
        theme::name(ui, tr!("Start"));
        ui.label(crate::timeline::sound_time(rate, e.start));
        ui.end_row();
        theme::name(ui, tr!("Length"));
        ui.label(crate::timeline::sound_time(rate, e.length));
        ui.end_row();
        // With points, the volume at the cursor: changing it makes one there.
        theme::name(ui, tr!("Volume"));
        let id = ui.next_auto_id();
        let mut db = crate::hand::value(ui, id).unwrap_or_else(|| e.volume_at(local));
        let slider = crate::grip::slider(ui, &mut db, -60.0..=crate::timeline::LOUDEST_CLIP, |s| s.suffix(" dB"));
        let moved = slider.changed().then_some(db);
        let done = match &mut e.volume {
            Some(v) => crate::hand::set(ui, v, moved, Grip { id, t: local, near: half_frame(rate), held: slider.dragged(), at: &crate::hand::along(-60.0, crate::timeline::LOUDEST_CLIP) }),
            None => {
                e.gain_db = db;
                moved.is_some()
            }
        };
        if done {
            changed = Some(n_("Clip volume"));
        }
        ui.end_row();
        theme::name(ui, "");
        ui.horizontal(|ui| match e.volume.as_ref().map(|v| v.keys().len()) {
            Some(n) => {
                ui.label(theme::note(trn!("{n} point", "{n} points", n)));
                if theme::tool(ui, icons::TRASH, tr!("Remove volume envelope")).clicked() {
                    e.set_gain(e.volume_at(local));
                    changed = Some(n_("Clip volume"));
                }
            }
            None => {
                if ui.button(icons::with(icons::KEY, tr!("Volume envelope"))).on_hover_text(tr!("Points along the clip, each with its volume: double-click the line to add some, drag them")).clicked() {
                    e.volume_mut();
                    changed = Some(n_("Clip volume"));
                }
            }
        });
        ui.end_row();
        // The sound of a sound effect has a pitch of its own, further down.
        if (!has_pitch || e.semitones != 0.0) && crate::pitch::rows(ui, e) {
            changed = Some(n_("Pitch"));
        }
        let max = e.length;
        if fade_ui(ui, tr!("Fade-in"), &mut e.fade_in, max, "fi_a", (true, true)) || fade_ui(ui, tr!("Fade-out"), &mut e.fade_out, max, "fo_a", (true, false)) {
            changed = Some(n_("Fade"));
        }
    });
    let (media, stream, fx) = (e.media, e.stream, e.fx.clone());
    let effect = rveg_engine::sounds::is_effect(&st.doc.project, &st.rt, media);
    let sound = if effect { sound_section(ui, st, id, media) } else { None };

    // ---- Velocity ----
    let e = edit::audio_event_mut(&mut st.doc.project, id)?;
    let points = e.velocity.as_ref().filter(|_| follows.is_none()).map(|v| trn!("{n} point", "{n} points", v.keys().len()));
    let mut select = None;
    let mut chosen = None;
    let (mut ramp, mut own) = (None, None);
    // Rarely changed on a sound: closed, unless it has a curve of its own.
    if theme::fold(ui, "sound speed", &icons::with(icons::SPEED, tr!("Speed (velocity)")), points.as_deref(), points.is_some()) {
        grid(ui, "audio_speed", |ui| {
            if follows.is_none() {
                theme::name(ui, tr!("Playback rate"));
                if rate_editor(ui, &mut e.playback_rate) {
                    changed = Some(n_("Playback rate"));
                }
                ui.end_row();
            }
            chosen = sound_speed_row(ui, mode, picture.is_some());
        });
        match follows {
            Some(picture) => {
                ui.label(theme::note(tr!("It takes the speed of its picture, always in sync with it.")));
                if ui.button(tr!("Select its picture")).clicked() {
                    select = Some(picture);
                }
            }
            None => {
                changed = velocity_editor(ui, &mut e.velocity, Some(&mut e.pitch), &mut st.points_follow, local, rate).or(changed);
                if theme::subfold(ui, "sound ramps", tr!("Speed ramps"), e.velocity.is_some()) {
                    own = crate::ramps::section(ui, &mut st.own_ramps, e.velocity.as_ref(), e.length);
                    if own.is_some() {
                        ui.label(theme::strong(tr!("Ready-made")));
                    }
                    ramp = Some(crate::rhythm::ramps_section(ui, &mut st.rhythm, id, (e.velocity.as_ref(), e.length), None, false, &None).0);
                }
            }
        }
    }
    if let Some(mode) = chosen {
        set_sound_speed(&mut st.doc.project, &[id], mode);
        changed = Some(n_("Sound at another speed"));
    }
    if let Some(c) = ramp.and_then(|ask| crate::rhythm::ramps_done(st, id, ask)) {
        changed = Some(c);
    }
    if let Some(c) = own.and_then(|ask| crate::ramps::done(st, id, ask)) {
        changed = Some(c);
    }
    if let Some(picture) = select {
        st.selection = vec![picture];
    }
    let open_fx = fx_section(ui, "event effects", tr!("Effects"), &registry, &fx);
    if open_fx {
        st.fx_target = Some(FxTarget::AudioEvent(id));
        st.show_tab(Tab::Fx);
    }
    // A sound effect has no beat to look for, unlike a piece of music.
    if effect {
        return sound.or(changed);
    }
    if !theme::fold(ui, "beat", &icons::with(icons::BEAT, tr!("Beat")), None, true) {
        return changed;
    }
    crate::rhythm::beat_section(ui, st, media, stream).or(changed)
}

/// The sound of a sound effect clip. Several clips may play the same sound: they change together,
/// unless this one is given its own.
fn sound_section(ui: &mut egui::Ui, st: &mut State, id: rveg_engine::Id, media: rveg_engine::Id) -> Changed {
    if !st.doc.project.media_item(media).is_some_and(|m| matches!(m.source, MediaSource::AudioGenerator { .. })) {
        return None;
    }
    theme::section(ui, &icons::with(icons::SPEAKER, tr!("Sound")));
    let others = rveg_engine::sounds::uses(&st.doc.project, media).saturating_sub(1);
    let mut changed = None;
    if others > 0 {
        ui.label(theme::note(trn!("{n} other clip plays this sound: it changes too.", "{n} other clips play this sound: they change too.", others)));
        if ui.button(tr!("Change only this clip")).on_hover_text(tr!("Gives this clip a sound of its own")).clicked() {
            rveg_engine::sounds::make_own(&mut st.doc.project, id);
            changed = Some(n_("Sound effect"));
        }
    }
    sound_settings(ui, st, media).or(changed)
}

/// Settings of a generated sound, and another variation of it.
fn sound_settings(ui: &mut egui::Ui, st: &mut State, media: rveg_engine::Id) -> Changed {
    let MediaSource::AudioGenerator { generator } = &st.doc.project.media_item(media)?.source else { return None };
    let info = st.rt.registry.info(&generator.plugin)?;
    let mut values = generator.params.clone();
    // Made once and for all: nothing to animate.
    let mut changed = params_ui_with(ui, info, &[], &mut values, Time::ZERO, Moves::Nothing, None);
    if info.params.iter().any(|s| s.id == "seed") && ui.button(icons::with(icons::DICE, tr!("Another variation"))).on_hover_text(tr!("The same sound, a little different: so that one heard several times does not sound copied")).clicked() {
        values = crate::sound_library::other_variation(&values);
        changed = true;
    }
    if !changed {
        return None;
    }
    crate::sound_library::change(st, media, values);
    Some(n_("Sound effect"))
}

/// Whether the titles of a track are the subtitles of the movie, and in which language.
fn subtitle_rows(ui: &mut egui::Ui, p: &mut Project, track: usize) -> Changed {
    let t = &p.video_tracks[track];
    if !subtitles::may_hold_them(p, t) {
        return None;
    }
    let before = SubtitleTrack { on: subtitles::holds_them(p, t), language: t.subtitles.as_ref().map(|s| s.language.clone()).unwrap_or_default() };
    let mut now = before.clone();
    theme::name(ui, tr!("Subtitles"));
    ui.checkbox(&mut now.on, tr!("Its titles are subtitles")).on_hover_text(tr!("An export can then keep them out of the picture, in the file or beside it: whoever watches the movie shows or hides them"));
    ui.end_row();
    if now.on {
        theme::name(ui, tr!("Language"));
        let name = |code: &str| subtitles::language_name(code).unwrap_or(trc("language", "Not said"));
        theme::combo("subtitle language").selected_text(name(&now.language)).width(168.0).show_ui(ui, |ui| {
            for code in std::iter::once("").chain(rveg_media::speech::LANGUAGES.iter().map(|l| l.0)) {
                ui.selectable_value(&mut now.language, code.to_owned(), name(code));
            }
        });
        ui.end_row();
    }
    if now == before {
        return None;
    }
    p.video_tracks[track].subtitles = Some(now);
    Some(n_("Subtitles of a track"))
}

fn track_ui(ui: &mut egui::Ui, st: &mut State, kind: Kind, track: usize) -> Changed {
    let rt = st.rt.clone();
    let rate = st.doc.project.settings.frame_rate;
    let t = st.cursor;
    let mut changed = None;
    let mut open_fx = None;
    match kind {
        Kind::Video => {
            st.doc.project.video_tracks.get(track)?;
            theme::title(ui, icons::TRACKS, &tr!("Video track {number}", number = track + 1), "");
            let (project, hover) = (&mut st.doc.project, &mut st.blend_hover);
            grid(ui, "piste_v", |ui| {
                let tr = &mut project.video_tracks[track];
                theme::name(ui, tr!("Name"));
                if ui.text_edit_singleline(&mut tr.name).changed() {
                    changed = Some(n_("Rename track"));
                }
                ui.end_row();
                if mute_solo(ui, &mut tr.muted, &mut tr.solo, tr!("Only solo tracks play (video and audio separately)")) {
                    changed = Some(n_("Mute / solo"));
                }
                theme::name(ui, tr!("Level (opacity)"));
                if float_env(ui, &mut tr.opacity, (0.0, 1.0, 0.0), "", t, rate) {
                    changed = Some(n_("Opacity"));
                }
                ui.end_row();
                theme::name(ui, tr!("Blend mode")).on_hover_text(tr!("How the track mixes with the tracks below it. Hover a mode to see it in the preview"));
                let target = BlendTarget::Track(tr.id);
                if blend_menu(ui, "blend", &mut tr.blend, target, hover) {
                    changed = Some(n_("Compositing mode"));
                }
                ui.end_row();
                if let Some(c) = crate::compositing_ui::matte_rows(ui, project, track) {
                    changed = Some(c);
                }
                if let Some(c) = subtitle_rows(ui, project, track) {
                    changed = Some(c);
                }
            });
            let tr = st.doc.project.video_tracks.get_mut(track)?;
            if fx_section(ui, "track effects", tr!("Track FX"), &rt.registry, &tr.fx) {
                open_fx = Some(FxTarget::VideoTrack(tr.id));
            }
        }
        Kind::Audio => {
            let id = st.doc.project.audio_tracks.get(track)?.id;
            theme::title(ui, icons::TRACKS, &tr!("Audio track {number}", number = track + 1), "");
            let (project, mut to) = (&mut st.doc.project, None);
            grid(ui, "piste_a", |ui| {
                let around = project.settings.is_around();
                let tr = &mut project.audio_tracks[track];
                theme::name(ui, tr!("Name"));
                if ui.text_edit_singleline(&mut tr.name).changed() {
                    changed = Some(n_("Rename track"));
                }
                ui.end_row();
                if mute_solo(ui, &mut tr.muted, &mut tr.solo, tr!("Only solo tracks play (video and audio separately)")) {
                    changed = Some(n_("Mute / solo"));
                }
                theme::name(ui, tr!("Volume"));
                if float_env(ui, &mut tr.volume_db, (-60.0, 12.0, 0.0), "dB", t, rate) {
                    changed = Some(n_("Volume"));
                }
                ui.end_row();
                theme::name(ui, tr!("Pan")).on_hover_text(tr!("−1: full left · 0: center · 1: full right"));
                if float_env(ui, &mut tr.pan, (-1.0, 1.0, 0.0), "", t, rate) {
                    changed = Some(n_("Pan"));
                }
                ui.end_row();
                if around {
                    changed = crate::around_ui::rows(ui, &mut tr.around, t, rate).or(changed);
                }
                theme::name(ui, tr!("Goes to")).on_hover_text(tr!("A bus gathers several tracks under one volume and the same effects, before the master bus"));
                to = crate::buses_ui::choice(ui, project, id);
                ui.end_row();
            });
            if let Some(to) = to {
                crate::buses_ui::send(st, &[id], to);
                return None;
            }
            changed = crate::buses_ui::parts(ui, st, id).or(changed);
            changed = crate::duck_ui::settings(ui, st, id).or(changed);
            let tr = &st.doc.project.audio_tracks[track];
            if fx_section(ui, "track effects", tr!("Track FX (audio)"), &rt.registry, &tr.fx) {
                open_fx = Some(FxTarget::AudioTrack(tr.id));
            }
        }
    }
    if let Some(target) = open_fx {
        st.fx_target = Some(target);
        st.show_tab(Tab::Fx);
    }
    changed
}

/// "Mute" and "Solo" checkboxes of a track (two grid rows).
pub(crate) fn mute_solo(ui: &mut egui::Ui, muted: &mut bool, solo: &mut bool, solo_tip: &str) -> bool {
    theme::name(ui, tr!("Mute"));
    let a = ui.checkbox(muted, "").changed();
    ui.end_row();
    theme::name(ui, tr!("Solo"));
    let b = ui.checkbox(solo, "").on_hover_text(solo_tip).changed();
    ui.end_row();
    a || b
}

/// Section with the summary of an effect chain, and a button to open it in the "Effects" panel.
pub(crate) fn fx_section(ui: &mut egui::Ui, key: &str, title: &str, registry: &Registry, chain: &[PluginRef]) -> bool {
    let count = (!chain.is_empty()).then(|| chain.len().to_string());
    if !theme::fold(ui, key, title, count.as_deref(), true) {
        return false;
    }
    if chain.is_empty() {
        ui.label(theme::note(tr!("No effects.")));
    }
    for fx in chain {
        let name = registry.info(&fx.plugin).map_or(called(fx), |i| name_of(i));
        theme::line(ui, if fx.enabled { RichText::new(name) } else { RichText::new(tr!("{name} (bypassed)", name = name)).color(theme::FAINT) });
    }
    ui.button(icons::with(icons::WAND, tr!("FX…"))).on_hover_text(tr!("Opens the “Effects” panel: add, adjust, reorder")).clicked()
}

fn media_ui(ui: &mut egui::Ui, st: &mut State, media: rveg_engine::Id) -> Changed {
    let rt = st.rt.clone();
    let rate = st.doc.project.settings.frame_rate;
    let error = rt.error(media).map(str::to_owned);
    let duration = if st.doc.project.open_timeline == Some(media) { Some(st.doc.project.duration()) } else { rt.duration(media) };
    let mut changed = None;
    let m = st.doc.project.media.iter_mut().find(|m| m.id == media)?;
    let icon = match (rt.has_video(media), rt.has_audio(media)) {
        _ if m.source == MediaSource::Timeline => icons::TIMELINE,
        (false, true) => icons::MUSIC,
        (true, _) if duration.is_some() => icons::FILM,
        _ => icons::IMAGE,
    };
    theme::title(ui, icon, &m.name, i18n::trc("media item", "Media"));
    grid(ui, "media", |ui| {
        theme::name(ui, tr!("Name"));
        if ui.text_edit_singleline(&mut m.name).changed() {
            changed = Some(n_("Rename media"));
        }
        ui.end_row();
        theme::name(ui, tr!("Length"));
        ui.label(duration.map_or(tr!("unlimited").into(), |d| rate.timecode(d)));
        ui.end_row();
    });
    if let Some(e) = error {
        ui.label(theme::warning(if rt.is_offline(media) { tr!("Offline: {error}", error = e) } else { e }));
    }
    changed = changed.or(crate::labels_ui::section(ui, st, media));
    let m = st.doc.project.media.iter_mut().find(|m| m.id == media)?;
    match &mut m.source {
        MediaSource::File { path } => {
            theme::section(ui, tr!("File"));
            ui.label(theme::note(rt.resolve(path).display().to_string()));
            if let Some((w, h, r)) = rt.video_format(media) {
                let still = rt.duration(media).is_none();
                ui.label(if still { tr!("Image {width}×{height}", width = w, height = h) } else { tr!("Video {width}×{height} at {fps} fps", width = w, height = h, fps = crate::app::fps_label(r)) });
            }
            if rt.decoder(media).is_some_and(|d| d.for_card()) {
                ui.label(theme::note(tr!("Read by the graphics card")));
            }
            if rt.own_sounds(media) == 1 {
                ui.label(theme::note(tr!("With audio")));
            }
            changed = changed.or(crate::series_ui::section(ui, st, media));
            crate::clip_sounds::section(ui, st, media);
        }
        MediaSource::VideoGenerator { generator, width, height } => {
            theme::section(ui, tr!("Video generator"));
            grid(ui, "gen_taille", |ui| {
                theme::name(ui, tr!("Size"));
                ui.horizontal(|ui| {
                    changed = changed.or((ui.add(egui::DragValue::new(width).range(16..=7680)).changed() | ui.add(egui::DragValue::new(height).range(16..=4320)).changed()).then_some(n_("Generator size")));
                });
                ui.end_row();
            });
            if let Some(info) = rt.registry.info(&generator.plugin) {
                if params_ui(ui, info, &mut generator.params, Time::ZERO, rate) {
                    changed = Some(n_("Generator"));
                }
            }
        }
        MediaSource::Timeline => {
            ui.add_space(4.0);
            let here = st.doc.project.open_timeline == Some(media);
            if ui.add_enabled(!here, egui::Button::new(icons::with(icons::TIMELINE, tr!("Open this timeline")))).clicked() {
                crate::timelines_ui::open(st, media);
            }
        }
        MediaSource::AudioGenerator { .. } => {
            theme::section(ui, tr!("Audio generator (sound effect)"));
            return sound_settings(ui, st, media).or(changed);
        }
    }
    changed
}

/// Nothing is selected: project summary. The settings are in the
/// "Project properties" window (Ctrl+K).
fn project_ui(ui: &mut egui::Ui, st: &mut State) {
    let s = &st.doc.project.settings;
    match crate::timelines_ui::open_name(&st.doc.project) {
        Some(name) => theme::title(ui, icons::TIMELINE, &name, i18n::trc("media item", "Timeline")),
        None => theme::title(ui, icons::PROJECT, tr!("Project"), ""),
    };
    ui.label(theme::note(tr!("Nothing is selected.")));
    theme::line(ui, RichText::new(format!("{}{}", tr!("{width}×{height} · {fps} fps · {rate} Hz", width = s.width, height = s.height, fps = fps_label(s.frame_rate), rate = s.sample_rate), if s.is_around() { " · 5.1" } else { "" })));
    if ui.button(tr!("Project properties…")).on_hover_text(keys::with_key(tr!("Format, frame rate, audio, output FX"), Cmd::ProjectProperties)).clicked() {
        st.show_tab(Tab::Project);
    }
    crate::markers_ui::all_of_them(ui, st);
}

/// Frame rates offered in the menu; any other value from 1 to 1000 fps can be typed.
const COMMON_RATES: [(&str, FrameRate); 17] = [
    ("23,976", FrameRate::FPS_23_976),
    ("24", FrameRate::FPS_24),
    ("25", FrameRate::FPS_25),
    ("29,97", FrameRate::FPS_29_97),
    ("30", FrameRate::FPS_30),
    ("50", FrameRate::FPS_50),
    ("59,94", FrameRate::FPS_59_94),
    ("60", FrameRate::FPS_60),
    ("120", FrameRate::FPS_120),
    ("144", FrameRate::new(144, 1)),
    ("165", FrameRate::new(165, 1)),
    ("240", FrameRate::FPS_240),
    ("300", FrameRate::new(300, 1)),
    ("480", FrameRate::new(480, 1)),
    ("600", FrameRate::new(600, 1)),
    ("960", FrameRate::new(960, 1)),
    ("1000", FrameRate::new(1000, 1)),
];

/// Free frame-rate field: type "144", "29.97" or "1000", then Enter.
/// `key`: whose it is.
pub(crate) fn frame_rate_field(ui: &mut egui::Ui, key: &str, rate: &mut FrameRate) -> bool {
    let id = egui::Id::unique(("rveg_cadence_libre", key));
    let err_id = id.with("erreur");
    let mut changed = false;
    ui.horizontal(|ui| {
        let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| fps_label(*rate));
        let resp = ui.add(egui::TextEdit::singleline(&mut text).desired_width(64.0)).on_hover_text(tr!("Type a frame rate from 1 to 1000 fps (29.97 · 144 · 1000…), then press Enter"));
        // Text being typed: kept from one frame to the next until Enter (or a click elsewhere).
        if resp.changed() {
            ui.data_mut(|d| d.insert_temp(id, text.clone()));
        }
        if resp.lost_focus() {
            ui.data_mut(|d| d.remove::<String>(id));
            if text.trim() != fps_label(*rate) {
                match FrameRate::parse(&text) {
                    Some(r) => {
                        ui.data_mut(|d| d.remove::<String>(err_id));
                        if r != *rate {
                            *rate = r;
                            changed = true;
                        }
                    }
                    None => {
                        let err = tr!("“{text}”: type a frame rate from 1 to {max} fps", text = text.trim(), max = FrameRate::MAX_FPS);
                        ui.data_mut(|d| d.insert_temp(err_id, err));
                    }
                }
            }
        }
        ui.label(tr!("fps"));
        ui.menu_button(tr!("Common"), |ui| {
            for (label, r) in COMMON_RATES {
                let label = if i18n::language().decimal_comma() { label.to_owned() } else { label.replace(',', ".") };
                if ui.selectable_label(*rate == r, tr!("{fps} fps", fps = label)).clicked() {
                    if *rate != r {
                        *rate = r;
                        changed = true;
                    }
                    ui.data_mut(|d| d.remove::<String>(err_id));
                    ui.close();
                }
            }
        });
    });
    changed
}

/// Message for a refused frame rate, shown under the settings grid.
fn frame_rate_error(ui: &mut egui::Ui) {
    let err_id = egui::Id::unique("rveg_cadence_libre").with("erreur");
    if let Some(err) = ui.data(|d| d.get_temp::<String>(err_id)) {
        ui.label(theme::warning(err));
    }
}

/// "Project" panel (Ctrl+K): format, sound, output effects.
pub fn project_panel(ui: &mut egui::Ui, st: &mut State) {
    ui.label(theme::note(tr!("{key} to open or close it", key = keys::said(Cmd::ProjectProperties))));
    if let Some(label) = project_settings(ui, st) {
        st.live(label);
    }
}

/// What the "Effects" panel shows: the chosen target (fx icon of an event, FX button
/// of a track, of the mixer…) if it still exists, otherwise the selection.
pub(crate) fn fx_target(st: &State) -> Option<FxTarget> {
    let p = &st.doc.project;
    let exists = |t: &FxTarget| match *t {
        FxTarget::Event(id) => edit::video_event(p, id).is_some(),
        FxTarget::AudioEvent(id) => edit::audio_event(p, id).is_some(),
        FxTarget::VideoTrack(id) => p.video_tracks.iter().any(|t| t.id == id),
        FxTarget::AudioTrack(id) => p.audio_tracks.iter().any(|t| t.id == id),
        FxTarget::Bus(id) => p.bus(id).is_some(),
        FxTarget::VideoOutput | FxTarget::Master => true,
    };
    st.fx_target.filter(exists).or_else(|| fx_selected(st))
}

/// The clip, the track or the bus selected.
pub(crate) fn fx_selected(st: &State) -> Option<FxTarget> {
    let p = &st.doc.project;
    match (st.selection.as_slice(), st.selected_track) {
        ([id], _) if edit::video_event(p, *id).is_some() => Some(FxTarget::Event(*id)),
        ([id], _) if edit::audio_event(p, *id).is_some() => Some(FxTarget::AudioEvent(*id)),
        ([], Some((Kind::Video, i))) => p.video_tracks.get(i).map(|t| FxTarget::VideoTrack(t.id)),
        ([], Some((Kind::Audio, i))) => p.audio_tracks.get(i).map(|t| FxTarget::AudioTrack(t.id)),
        ([], None) => st.selected_bus.map(FxTarget::Bus).or(st.selected_master.then_some(FxTarget::Master)),
        _ => None,
    }
}

/// Other targets, always reachable: the output buses.
fn buses(ui: &mut egui::Ui, st: &mut State) {
    let mut shown = fx_target(st);
    let mut all = vec![(Some(FxTarget::VideoOutput), tr!("Video output"), ""), (Some(FxTarget::Master), tr!("Audio master"), "")];
    all.extend(st.doc.project.buses.iter().map(|b| (Some(FxTarget::Bus(b.id)), b.name.as_str(), "")));
    ui.horizontal(|ui| {
        ui.label(theme::note(tr!("Bus:")));
        if theme::choice(ui, &mut shown, &all) {
            st.fx_target = shown;
        }
    });
}

/// "Effects" panel: the effect chain of a video event, a track or a bus, over the keyframes of its
/// animated settings ([`crate::fx_keys`]).
pub fn fx_panel(ui: &mut egui::Ui, st: &mut State) {
    st.fx_keys.let_go(ui);
    let Some(target) = fx_target(st) else {
        buses(ui, st);
        theme::empty(ui, icons::WAND, tr!("Click the “fx” icon of a video event, or the FX button of a track or of a mixer channel: its effects show here."));
        return;
    };
    let (keys, lanes) = crate::fx_keys::layout(ui, st, target);
    // On a small screen, the panel scrolls as a whole rather than leave no room to the settings.
    const LEAST: f32 = 100.0;
    let room = ui.available_height() - keys;
    if room < LEAST || keys == 0.0 {
        theme::scroll(ui, "effects", |ui| {
            fx_settings(ui, st, target);
            crate::fx_keys::show(ui, st, target, lanes);
        });
        return;
    }
    let area = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), room));
    let mut above = ui.new_child(egui::UiBuilder::new().max_rect(area));
    above.set_clip_rect(area.expand2(egui::vec2(theme::MARGIN, 0.0)).intersect(ui.clip_rect()));
    theme::scroll(&mut above, "effects", |ui| fx_settings(ui, st, target));
    ui.advance_cursor_after_rect(area);
    crate::fx_keys::show(ui, st, target, lanes);
}

/// The effects of `target`, one after the other, with their settings.
fn fx_settings(ui: &mut egui::Ui, st: &mut State, target: FxTarget) {
    buses(ui, st);
    let rt = st.rt.clone();
    let rate = st.doc.project.settings.frame_rate;
    let cursor = st.cursor;
    let seen = crate::window_overlay::Seen::of(st, target);
    let media = if let FxTarget::Event(id) = target { edit::video_event(&st.doc.project, id).map(|e| e.media) } else { None };
    let p = &mut st.doc.project;
    let t_start = match target {
        FxTarget::Event(id) => edit::video_event(p, id).map_or(Time::ZERO, |e| e.start),
        FxTarget::AudioEvent(id) => edit::audio_event(p, id).map_or(Time::ZERO, |e| e.start),
        _ => Time::ZERO,
    };
    let (title, chain, kind, t, salt) = match target {
        FxTarget::Event(id) => {
            let name = edit::video_event(p, id).and_then(|e| p.media_item(e.media)).map_or("?".to_owned(), |m| m.name.clone());
            let Some(e) = edit::video_event_mut(p, id) else { return };
            let local = (cursor - e.start).max(Time::ZERO).min(e.length);
            (name, &mut e.fx, ChainKind::Video, local, "fxp_ev")
        }
        FxTarget::AudioEvent(id) => {
            let name = edit::audio_event(p, id).map_or("?".to_owned(), |e| crate::clip_sounds::clip_name(p, &st.rt, e));
            let Some(e) = edit::audio_event_mut(p, id) else { return };
            let local = (cursor - e.start).max(Time::ZERO).min(e.length);
            (name, &mut e.fx, ChainKind::Audio, local, "fxp_aev")
        }
        FxTarget::VideoTrack(id) => {
            let Some((i, tr)) = p.video_tracks.iter_mut().enumerate().find(|(_, t)| t.id == id) else { return };
            (tr!("Video track {number} · {name}", number = i + 1, name = tr.name), &mut tr.fx, ChainKind::Video, cursor, "fxp_pv")
        }
        FxTarget::AudioTrack(id) => {
            let Some((i, tr)) = p.audio_tracks.iter_mut().enumerate().find(|(_, t)| t.id == id) else { return };
            (tr!("Audio track {number} · {name}", number = i + 1, name = tr.name), &mut tr.fx, ChainKind::Audio, cursor, "fxp_pa")
        }
        FxTarget::Bus(id) => {
            let Some(b) = p.bus_mut(id) else { return };
            (tr!("Audio bus · {name}", name = b.name), &mut b.fx, ChainKind::Audio, cursor, "fxp_bus")
        }
        FxTarget::VideoOutput => (tr!("Video output (whole frame)").to_owned(), &mut p.video_output_fx, ChainKind::Video, cursor, "fxp_sortie"),
        FxTarget::Master => (tr!("Audio master bus").to_owned(), &mut p.master_fx, ChainKind::Audio, cursor, "fxp_maitre"),
    };
    let hint = match kind {
        ChainKind::Video => tr!("Video FX, applied from top to bottom. An animated setting changes at the cursor time."),
        ChainKind::Audio => tr!("Audio FX, applied from top to bottom."),
    };
    let icon = if matches!(kind, ChainKind::Video) { icons::FILM } else { icons::SPEAKER };
    ui.horizontal(|ui| {
        ui.allocate_ui(egui::vec2(theme::beside(ui, 1), 28.0), |ui| theme::title(ui, icon, &title, ""));
        theme::help(ui, hint);
    });
    let (start, framed_from) = match target {
        FxTarget::Event(_) => (t_start, rveg_engine::framed_from(&rt, chain)),
        FxTarget::AudioEvent(_) => (t_start, chain.len()),
        _ => (Time::ZERO, chain.len()),
    };
    let (library, clipboard) = match kind {
        ChainKind::Video => (Library::Video(&mut st.fx_library), &mut st.fx_clipboard),
        ChainKind::Audio => (Library::Audio(&mut st.audio_library), &mut st.audio_fx_clipboard),
    };
    let mut flare = None;
    let tools = ChainTools {
        library,
        flare: &mut flare,
        windows: &mut st.windows,
        clipboard,
        status: &mut st.status,
        pick: &mut st.pick,
        target,
        mask: &mut st.fx_mask,
        drawing: &mut st.masks.drawing,
        crosses: &mut st.crosses,
        cutouts: &mut st.cutouts,
        media,
        seen,
        start,
        framed_from,
    };
    let before = chain.len();
    let changed = fx_chain(ui, &rt.registry, chain, kind, t, rate, salt, tools);
    let more = chain.len() > before;
    let still = chain.iter().any(|f| f.params.values().any(|v| matches!(v, ParamValue::Float(_)))) && !chain.iter().any(crate::fx_keys::is_animated);
    if let FxTarget::Bus(bus) = target
        && more
        && crate::buses_ui::settle_added(p, bus, before, &rt.registry)
    {
        st.status = tr!("This bus only gets parts of the sounds: the effect gives only what it adds").into();
    }
    if changed {
        st.live(n_("Effects"));
    }
    if let Some(index) = flare {
        crate::flare_ui::open(st, target, index);
    }
    if still {
        ui.add_space(4.0);
        ui.label(theme::note(icons::with(icons::KEY, tr!("The key button of a setting animates it: its keyframes show here, on a timeline."))));
    }
}

/// The width or the height of a project.
pub(crate) const FRAME_SIDES: std::ops::RangeInclusive<u32> = 16..=8192;

fn project_settings(ui: &mut egui::Ui, st: &mut State) -> Changed {
    let rt = st.rt.clone();
    let t = st.cursor;
    let mut level_asked = false;
    let mut changed = None;
    let p = &mut st.doc.project;
    let rate = p.settings.frame_rate;
    theme::section(ui, tr!("Format"));
    if let Some(open) = p.open_timeline.filter(|_| !p.timelines.is_empty()).and_then(|id| p.media_item(id)) {
        ui.label(theme::note(tr!("The frame size, the motion blur and the output effects are those of “{name}”; the rest is the same for every timeline of the project.", name = open.name)));
    }
    grid(ui, "projet", |ui| {
        let s = &mut p.settings;
        theme::name(ui, tr!("Frame size"));
        ui.horizontal(|ui| {
            let mut side = |ui: &mut egui::Ui, side: &mut u32| {
                let before = *side;
                if ui.add(egui::DragValue::new(side).range(FRAME_SIDES)).changed() {
                    // Encoders want even sizes: up when it grows, down when it shrinks.
                    *side = if *side < before { *side / 2 * 2 } else { side.next_multiple_of(2) };
                    changed = Some(n_("Frame size"));
                }
            };
            side(ui, &mut s.width);
            ui.label("×");
            side(ui, &mut s.height);
        });
        ui.end_row();
        theme::name(ui, tr!("Frame rate"));
        if frame_rate_field(ui, "project", &mut s.frame_rate) {
            changed = Some(n_("Frame rate"));
        }
        ui.end_row();
        theme::name(ui, tr!("Audio"));
        ui.horizontal(|ui| {
            theme::combo("frequence").selected_text(format!("{} Hz", s.sample_rate)).show_ui(ui, |ui| {
                for r in [44_100, 48_000, 96_000] {
                    if ui.selectable_value(&mut s.sample_rate, r, format!("{r} Hz")).changed() {
                        changed = Some(n_("Sample rate"));
                    }
                }
            });
            let options = [
                (2, tr!("Stereo"), tr!("Two speakers or headphones: for nearly everything that is watched online")),
                (AROUND, "5.1", tr!("Six speakers around who listens, for a home cinema: each track is placed in front or behind too, in the mixer. On two speakers, you hear what they would play of it")),
            ];
            let mut channels = if s.is_around() { AROUND } else { 2 };
            if theme::choice(ui, &mut channels, &options) {
                s.channels = channels;
                changed = Some(n_("Speakers of the project"));
            }
        });
        ui.end_row();
        theme::name(ui, tr!("Motion blur"));
        ui.horizontal(|ui| {
            let mut mb = s.motion_blur.unwrap_or(MotionBlur::new(0.0));
            let mut on = mb.is_on();
            if ui.checkbox(&mut on, "").on_hover_text(tr!("Turned off, it keeps its strength: turn it off and on to compare.")).changed() {
                mb.turn(on);
                s.motion_blur = Some(mb);
                changed = Some(n_("Motion blur"));
            }
            ui.add_enabled_ui(on, |ui| {
                let mut strength = mb.strength() * 100.0;
                let field = egui::DragValue::new(&mut strength).range(5.0..=100.0).speed(0.5).max_decimals(0).prefix(format!("{} ", tr!("Strength"))).suffix(" %");
                if ui.add(field).on_hover_text(tr!("How long the shutter stays open: 50%, like a film camera; 100%, very strong. It applies to every video, whatever its frame rate.")).changed() {
                    s.motion_blur = Some(MotionBlur::new(strength / 100.0));
                    changed = Some(n_("Motion blur"));
                }
            });
        });
        ui.end_row();
        theme::name(ui, tr!("Output"));
        ui.horizontal(|ui| {
            use rveg_video::color::{Hdr, HdrTransfer};
            let current = s.hdr.map(|h| h.transfer);
            let text = s.hdr.map_or("SDR — Rec.709", |h| h.transfer.label());
            theme::combo("sortie_hdr").selected_text(text).width(190.0).show_ui(ui, |ui| {
                if ui.selectable_label(current.is_none(), "SDR — Rec.709").on_hover_text(tr!("Standard video, 8-bit: plays everywhere.")).clicked() && current.is_some() {
                    s.hdr = None;
                    changed = Some(n_("SDR output"));
                }
                for tr in HdrTransfer::ALL {
                    let hint = match tr {
                        HdrTransfer::Pq => tr!("Rec.2020, 10-bit, HDR10 metadata: video platforms, HDR TVs."),
                        HdrTransfer::Hlg => tr!("Rec.2020, 10-bit: broadcast and phones; still watchable on an SDR screen."),
                    };
                    if ui.selectable_label(current == Some(tr), tr.label()).on_hover_text(hint).clicked() && current != Some(tr) {
                        s.hdr = Some(Hdr { transfer: tr, peak: s.hdr.map_or(1000.0, |h| h.peak) });
                        changed = Some(n_("HDR output"));
                    }
                }
            });
            if let Some(h) = &mut s.hdr {
                theme::combo("crete_hdr").selected_text(format!("{} cd/m²", h.peak.round())).width(96.0).show_ui(ui, |ui| {
                    for peak in [600.0, 1000.0, 2000.0, 4000.0] {
                        if ui.selectable_value(&mut h.peak, peak, format!("{peak} cd/m²")).changed() {
                            changed = Some(n_("HDR peak"));
                        }
                    }
                })
                .response
                .on_hover_text(tr!("Peak luminance: that of the mastering display. 1000 cd/m² is almost always right."));
            }
        });
        ui.end_row();
        theme::name(ui, tr!("Master volume"));
        if float_env(ui, &mut p.master_volume_db, (-60.0, 12.0, 0.0), "dB", t, rate) {
            changed = Some(n_("Master volume"));
        }
        ui.end_row();
        theme::name(ui, tr!("Loudness"));
        let level = p.loudness.as_ref().filter(|l| l.on).map_or_else(|| tr!("As mixed").to_owned(), |l| crate::loud_ui::lufs(l.target));
        level_asked = ui.button(level).on_hover_text(tr!("The level the whole comes out at. Click for its settings")).clicked();
        ui.end_row();
    });
    if level_asked {
        crate::loud_ui::show(st);
        return changed;
    }
    frame_rate_error(ui);
    ui.label(theme::note(tr!("Motion blur only shows in “Best” quality and in exports.")));
    if p.settings.hdr.is_some() {
        ui.label(theme::note(tr!("HDR: exported as HEVC or ProRes, Rec.2020 in 10-bit. SDR titles and sources have their white at 203 cd/m²; HDR and log sources keep their highlights up to the peak. The preview softens them on this SDR screen; the scopes measure in cd/m².")));
    }

    let video = fx_section(ui, "output effects", tr!("Video output FX"), &rt.registry, &p.video_output_fx);
    let audio = fx_section(ui, "master effects", tr!("Master bus FX (audio)"), &rt.registry, &p.master_fx);
    if video || audio {
        st.fx_target = Some(if video { FxTarget::VideoOutput } else { FxTarget::Master });
        st.show_tab(Tab::Fx);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_animated_setting_is_shown_without_being_changed() {
        let rate = FrameRate::FPS_30;
        let ramp = Envelope::ramp(Time::ZERO, 1.0, Time::from_seconds(1.0), 8.0, Curve::Smooth);
        for range in [(0.0, 20.0, 1.0), (0.0, 20.0, 0.0)] {
            let mut env = ramp.clone();
            let ctx = egui::Context::default();
            for frame in 0..30 {
                let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                    assert!(!float_env(ui, &mut env, range, "px", rate.time_of_frame(frame), rate), "changed at frame {frame}");
                });
            }
            assert_eq!(env, ramp);
        }
    }
}
