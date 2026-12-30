//! Audio FX library: the user's favorites and presets, ready-made presets (dialogue, voice changer,
//! radio & phone, rooms & echoes, music) and every audio effect by category, with a search field
//! and a sentence on each. Favorites (the star of a row) and presets (saved from the Effects panel)
//! are kept in `%APPDATA%\Rustyveg\audio_effects.json` ([`Shelf`]).
//!
//! ▶ listens before applying: the clip, the track or the whole mix plays at the cursor for a few
//! seconds through the effect, on a second output, without changing the project (a demo tune
//! when there is nothing to hear there). Dragging an entry onto an audio clip, an audio track,
//! or outside the tracks (master bus) applies it there; double-clicking applies it to
//! [`target`]: the selected audio clips, the selected audio track or bus, the audio clip at the
//! cursor, or else the master bus.

use std::sync::Arc;

use eframe::egui::{self, Align2, Sense, pos2, vec2};
use rveg_audio::presets::{AUDIO_PRESETS, PRESET_CATEGORIES, about};
use rveg_core::i18n::{n_, tr};
use rveg_core::params::values;
use rveg_core::{PluginRef, Time, tr, trn};
use rveg_engine::edit::{self, Kind};
use rveg_engine::plugins::{called, fresh, name_of};
use rveg_engine::{AudioEvent, Id, MediaSource, Project, ProjectSettings, Runtime, buses};

use crate::{icons, plugins_ui, theme};
use crate::app::{FxTarget, Payload, State};
use crate::library::folded;
use crate::shelf::Shelf;

/// How long ▶ plays (seconds).
pub const LISTEN: f64 = 6.0;

/// Effects picked in the library (one, or a preset's): what is dragged onto the timeline.
#[derive(Clone, Debug)]
pub struct Pick {
    pub chain: Vec<PluginRef>,
    pub name: String,
}

/// Where effects go.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Clips(Vec<Id>),
    Track(Id),
    Bus(Id),
    Master,
}

/// The library's own state: the search, the favorites and the user's presets.
pub struct AudioLibrary {
    search: String,
    pub shelf: Shelf,
}

impl Default for AudioLibrary {
    fn default() -> Self {
        AudioLibrary { search: String::new(), shelf: Shelf::new("audio_effects.json") }
    }
}

impl AudioLibrary {
    /// For captures.
    pub fn set_search(&mut self, text: &str) {
        self.search = text.replace('_', " ");
    }
}

/// What ▶ asked to hear; the app plays it on a second output, then forgets it.
pub struct Audition {
    /// The entry it plays (its button shows ■).
    pub key: String,
    pub project: Arc<Project>,
    /// Its own runtime (the demo tune), otherwise the project's.
    pub rt: Option<Arc<Runtime>>,
    pub from: Time,
    pub until: Time,
}

/// Where a double-click applies: the selected audio clips, the selected audio track or bus, the audio
/// clip at the cursor, or else the master bus.
pub fn target(st: &State) -> Target {
    let p = &st.doc.project;
    let clips: Vec<Id> = st.selection.iter().copied().filter(|id| edit::audio_event(p, *id).is_some()).collect();
    if !clips.is_empty() {
        return Target::Clips(clips);
    }
    if let Some((Kind::Audio, i)) = st.selected_track {
        if let Some(t) = p.audio_tracks.get(i) {
            return Target::Track(t.id);
        }
    }
    if let Some(bus) = st.selected_bus.filter(|id| p.bus(*id).is_some()) {
        return Target::Bus(bus);
    }
    if st.selected_master {
        return Target::Master;
    }
    match p.audio_tracks.iter().flat_map(|t| &t.events).find(|e| e.start <= st.cursor && st.cursor < e.end()) {
        Some(e) => Target::Clips(vec![e.id]),
        None => Target::Master,
    }
}

/// The target in words, after "add it to".
fn target_name(p: &Project, target: &Target) -> String {
    match target {
        Target::Clips(ids) if ids.len() == 1 => {
            let name = edit::audio_event(p, ids[0]).and_then(|e| p.media_item(e.media)).map_or("?", |m| m.name.as_str());
            tr!("the clip “{name}”", name = name)
        }
        Target::Clips(ids) => trn!("the {n} selected clip", "the {n} selected clips", ids.len()),
        Target::Track(id) => match p.audio_tracks.iter().enumerate().find(|(_, t)| t.id == *id) {
            Some((i, t)) => tr!("audio track {number} · {name}", number = i + 1, name = t.name),
            None => tr!("the master bus").into(),
        },
        Target::Bus(id) => p.bus(*id).map_or_else(|| tr!("the master bus").into(), |b| tr!("the bus “{name}”", name = b.name)),
        Target::Master => tr!("the master bus").into(),
    }
}

/// Adds `chain` at the end of the effects of `target`.
pub fn add_to(p: &mut Project, target: &Target, chain: &[PluginRef]) {
    match target {
        Target::Clips(ids) => {
            for id in ids {
                if let Some(e) = edit::audio_event_mut(p, *id) {
                    e.fx.extend(chain.iter().cloned());
                }
            }
        }
        Target::Track(id) => {
            if let Some(t) = p.audio_tracks.iter_mut().find(|t| t.id == *id) {
                t.fx.extend(chain.iter().cloned());
            }
        }
        Target::Bus(id) => {
            if let Some(b) = p.bus_mut(*id) {
                b.fx.extend(chain.iter().cloned());
            }
        }
        Target::Master => p.master_fx.extend(chain.iter().cloned()),
    }
}

/// Applies `pick` to `target` as one undo step, and shows the chain it went into.
pub fn apply(st: &mut State, target: &Target, pick: &Pick) {
    if pick.chain.is_empty() {
        return;
    }
    let label = match target {
        Target::Clips(_) => n_("Add clip effect"),
        Target::Track(_) => n_("Add track effect"),
        Target::Bus(_) => n_("Add bus effect"),
        Target::Master => n_("Add master effect"),
    };
    let (rt, mut made) = (st.rt.clone(), false);
    st.doc.edit(label, |p| {
        let before = if let Target::Bus(id) = target { p.bus(*id).map_or(0, |b| b.fx.len()) } else { 0 };
        add_to(p, target, &pick.chain);
        if let Target::Bus(id) = target {
            made = crate::buses_ui::settle_added(p, *id, before, &rt.registry);
        }
    });
    let name = &pick.name;
    st.status = match target {
        Target::Clips(ids) if ids.len() == 1 => {
            st.fx_target = Some(FxTarget::AudioEvent(ids[0]));
            tr!("“{name}” added to the audio clip", name = name)
        }
        Target::Clips(ids) => trn!("“{name}” added to {n} audio clip", "“{name}” added to {n} audio clips", ids.len(), name = name),
        Target::Track(id) => {
            st.fx_target = Some(FxTarget::AudioTrack(*id));
            tr!("“{name}” added to the audio track", name = name)
        }
        Target::Bus(id) => {
            st.fx_target = Some(FxTarget::Bus(*id));
            if made { tr!("“{name}” added to the bus: it gives only what it adds, the sounds are heard already", name = name) } else { tr!("“{name}” added to the bus", name = name) }
        }
        Target::Master => {
            st.fx_target = Some(FxTarget::Master);
            tr!("“{name}” added to the master bus", name = name)
        }
    };
    // Its window comes with a plug-in of others.
    if let ([fx], Some(shown)) = (&pick.chain[..], st.fx_target)
        && fx.state.is_none()
        && let Some(chain) = crate::plugin_windows::chain_of(&st.doc.project, shown).filter(|c| c.last() == Some(fx))
    {
        st.windows.open(shown, chain.len() - 1);
    }
}

/// What ▶ plays: a copy of the project with `chain` added to `target`, keeping only what the
/// target hears (its clips, its track, or the tracks of its bus), from the cursor (or the clip's start) for
/// [`LISTEN`] seconds. `None` when there is nothing to hear there.
pub fn audition(p: &Project, target: &Target, chain: &[PluginRef], cursor: Time) -> Option<(Project, Time, Time)> {
    let mut q = p.clone();
    let listen = Time::from_seconds(LISTEN);
    if *target != Target::Master {
        // What is listened to is heard, whatever is muted or soloed around it.
        q.buses.iter_mut().for_each(|b| (b.muted, b.solo) = (false, false));
    }
    let (from, until) = match target {
        Target::Clips(ids) => {
            let first = edit::audio_event(p, *ids.first()?)?;
            let from = if cursor >= first.start && cursor < first.end() { cursor } else { first.start };
            for t in &mut q.audio_tracks {
                t.events.retain(|e| ids.contains(&e.id));
                (t.muted, t.solo) = (false, false);
            }
            add_to(&mut q, target, chain);
            (from, (from + listen).min(first.end()))
        }
        Target::Track(id) => {
            q.audio_tracks.retain(|t| t.id == *id);
            for t in &mut q.audio_tracks {
                (t.muted, t.solo) = (false, false);
            }
            add_to(&mut q, target, chain);
            (cursor, cursor + listen)
        }
        Target::Bus(id) => {
            // All that comes to it, straight or through other buses. A bus that only gets parts: with the sounds they
            // are parts of, for how much of it there is.
            let heard: Vec<Id> = if buses::is_aside(p, *id) { buses::senders(p, *id) } else { vec![*id] };
            q.audio_tracks.iter_mut().for_each(|t| t.solo = heard.contains(&t.id));
            q.buses.iter_mut().for_each(|b| b.solo = heard.contains(&b.id));
            let plays = q.heard();
            q.audio_tracks.retain(|t| plays(t));
            add_to(&mut q, target, chain);
            (cursor, cursor + listen)
        }
        Target::Master => {
            add_to(&mut q, target, chain);
            (cursor, cursor + listen)
        }
    };
    let audible = {
        let heard = q.heard();
        q.audio_tracks.iter().filter(|t| heard(t)).flat_map(|t| &t.events).any(|e| e.start < until && e.end() > from)
    };
    audible.then_some((q, from, until))
}

/// The demo tune through `chain`, when the target has nothing to hear.
pub fn demo(chain: &[PluginRef]) -> (Project, Runtime) {
    let mut q = Project::new(ProjectSettings::default());
    let song = q.add_media(tr!("Demo music"), MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.demo_song", values([("length", (LISTEN as f32).into())])) });
    let id = q.new_id();
    let mut e = AudioEvent::new(id, song, Time::ZERO, Time::from_seconds(LISTEN));
    e.fx = chain.to_vec();
    q.add_audio_track("A1").add(e);
    let rt = Runtime::for_project(&q);
    (q, rt)
}

/// ▶ on `key`: plays it, or stops it if it is the one playing.
fn listen(st: &mut State, key: &str, target: &Target, pick: &Pick) {
    if st.audition.take().is_some_and(|a| a.key == key) {
        return;
    }
    let heard = audition(&st.doc.project, target, &pick.chain, st.cursor).map(|(mut q, from, until)| {
        if let Target::Bus(id) = target {
            let before = st.doc.project.bus(*id).map_or(0, |b| b.fx.len());
            crate::buses_ui::settle_added(&mut q, *id, before, &st.rt.registry);
        }
        (q, from, until)
    });
    let (project, rt, from, until) = match heard {
        Some((q, from, until)) => (q, None, from, until),
        None => {
            let (q, rt) = demo(&pick.chain);
            st.status = tr!("Nothing to hear at the cursor: “{name}” on the demo tune", name = pick.name);
            (q, Some(Arc::new(rt)), Time::ZERO, Time::from_seconds(LISTEN))
        }
    };
    st.audition = Some(Audition { key: key.to_owned(), project: Arc::new(project), rt, from, until });
}

/// One entry of the list.
struct Entry {
    key: String,
    name: String,
    hover: String,
    chain: Vec<PluginRef>,
    /// What it is found by: its name, its group, the effects it is made of, in the current language
    /// and in English.
    words: Vec<String>,
    /// One of the user's presets.
    own: bool,
}

/// A group of entries, with its title.
type Section = (String, Vec<Entry>);

enum Action {
    Apply(Target, Pick),
    Listen(String, Pick),
    Favorite(String),
    Delete(String),
}

/// Everything there is, by group: the user's presets, the ready-made ones, the effects.
fn sections(st: &State) -> Vec<Section> {
    let infos: Vec<_> = st.rt.registry.audio_fx.iter().map(|f| f.info()).collect();
    let fx_name = |r: &PluginRef| st.rt.registry.info(&r.plugin).map_or_else(|| called(r).to_owned(), |i| name_of(i).to_owned());
    // A preset: its effects under its name.
    let preset = |key: String, name: &str, mut words: Vec<String>, chain: Vec<PluginRef>, own: bool| {
        let made_of: Vec<String> = chain.iter().map(fx_name).collect();
        let hover = format!("{name}\n{}", made_of.join(" → "));
        words.push(name.to_owned());
        words.extend(made_of);
        Entry { key, name: name.to_owned(), hover, chain, words, own }
    };
    let mine = st.audio_library.shelf.presets().iter().map(|p| preset(p.key(), &p.name, Vec::new(), p.chain.clone(), true)).collect();
    let mut all: Vec<Section> = vec![(tr!("My presets").to_owned(), mine)];
    for cat in PRESET_CATEGORIES {
        let entries = AUDIO_PRESETS.iter().filter(|p| p.category == cat).map(|p| preset(p.id.to_owned(), tr(p.name), vec![tr(cat).to_owned(), p.name.to_owned()], p.plugins(), false)).collect();
        all.push((tr!("Presets · {name}", name = tr(cat)), entries));
    }
    let mut categories: Vec<&str> = Vec::new();
    for info in &infos {
        if !categories.contains(&info.category) {
            categories.push(info.category);
        }
    }
    for cat in categories {
        let entry = |i: &&'static rveg_core::PluginInfo| {
            let about = about(i.id).map_or("", tr);
            Entry {
                key: i.id.to_owned(),
                name: tr(i.name).to_owned(),
                hover: format!("{}\n{about}", tr(i.name)),
                chain: vec![PluginRef::with_defaults(i)],
                words: [tr(i.name), tr(cat), i.name, about].map(str::to_owned).to_vec(),
                own: false,
            }
        };
        all.push((tr(cat).to_owned(), infos.iter().filter(|i| i.category == cat).map(entry).collect()));
    }
    // Those made by others, by maker.
    let plugins = rveg_plugins::all();
    for (maker, some) in plugins_ui::by_maker(&plugins) {
        let entry = |f: &&'static rveg_plugins::Found| {
            let name = plugins_ui::shown_name(f, &plugins);
            Entry { key: f.info.id.to_owned(), hover: format!("{name}\n{}", plugins_ui::about(f)), chain: vec![fresh(&f.info)], words: vec![name.clone(), maker.to_owned(), f.format.name().to_owned(), tr!("Plug-ins").to_owned()], name, own: false }
        };
        all.push((tr!("Plug-ins · {name}", name = maker), some.iter().map(entry).collect()));
    }
    all
}

/// What the list shows: with a search, what it finds; otherwise the favorites first, in the order
/// they were chosen, then everything.
fn shown(st: &State) -> Vec<Section> {
    let mut all = sections(st);
    let query = folded(st.audio_library.search.trim());
    if query.is_empty() {
        let mut every: Vec<Entry> = sections(st).into_iter().flat_map(|(_, entries)| entries).collect();
        let favorites = st.audio_library.shelf.favorites().iter().filter_map(|k| every.iter().position(|e| e.key == *k).map(|i| every.swap_remove(i))).collect();
        all.insert(0, (icons::with(icons::STAR, tr!("Favorites")), favorites));
    } else {
        for (_, entries) in &mut all {
            entries.retain(|e| e.words.iter().any(|w| folded(w).contains(&query)));
        }
    }
    all.retain(|(_, entries)| !entries.is_empty());
    all
}

/// Applies the entry `key` where a double-click would (automated checks).
pub fn apply_key(st: &mut State, key: &str) {
    st.audio_library.shelf.load();
    if let Some(e) = sections(st).into_iter().flat_map(|(_, entries)| entries).find(|e| e.key == key) {
        let target = target(st);
        apply(st, &target, &Pick { chain: e.chain, name: e.name });
    }
}

/// Content of the "Audio FX" tab.
pub fn show(ui: &mut egui::Ui, st: &mut State) {
    st.audio_library.shelf.load();
    let target = target(st);
    let to = target_name(&st.doc.project, &target);
    ui.horizontal(|ui| {
        let width = theme::beside(ui, 2);
        theme::search(ui, &mut st.audio_library.search, tr!("Search an effect or a preset"), width);
        let button = theme::tool(ui, icons::PLUG, tr!("Audio plug-ins of this computer (CLAP, VST3)"));
        egui::Popup::menu(&button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| st.plugins.menu(ui));
        theme::help(ui, &tr!("Double-click: add to {target} · ▶: listen first · or drag onto a clip, a track, or outside the tracks for the master bus", target = to));
    });
    theme::line(ui, theme::note(tr!("Goes on: {target}", target = to)));
    ui.add_space(2.0);

    let sections = shown(st);
    if sections.is_empty() {
        theme::empty(ui, icons::SEARCH, tr!("Nothing found"));
        return;
    }

    let query = st.audio_library.search.trim().to_owned();
    let playing = st.audition.as_ref().map(|a| a.key.clone());
    // Where the menu of a row adds it: the target, the track of its clips, the master bus.
    let mut places = vec![target.clone()];
    if let Target::Clips(ids) = &target {
        places.extend(st.doc.project.audio_tracks.iter().find(|t| t.events.iter().any(|e| ids.contains(&e.id))).map(|t| Target::Track(t.id)));
    }
    if target != Target::Master {
        places.push(Target::Master);
    }
    let places: Vec<(Target, String)> = places.into_iter().map(|t| (t.clone(), target_name(&st.doc.project, &t))).collect();
    let shelf = &st.audio_library.shelf;
    let mut action = None;
    theme::scroll(ui, "audio effects", |ui| {
        for (title, entries) in &sections {
            // What is searched for shows, whatever was folded.
            if theme::fold(ui, ("audio effects", title, query.is_empty()), title, Some(&entries.len().to_string()), true) {
                ui.spacing_mut().item_spacing.y = 0.0;
                for e in entries {
                    row(ui, e, playing.as_deref() == Some(e.key.as_str()), shelf.is_favorite(&e.key), &places, title, &mut action);
                }
                ui.spacing_mut().item_spacing.y = 5.0;
            }
        }
    });
    match action {
        Some(Action::Apply(target, pick)) => apply(st, &target, &pick),
        Some(Action::Listen(key, pick)) => listen(st, &key, &target, &pick),
        Some(Action::Favorite(key)) => st.audio_library.shelf.toggle_favorite(&key),
        Some(Action::Delete(name)) => {
            st.audio_library.shelf.remove_preset(&name);
            st.status = tr!("Preset “{name}” deleted", name = name);
        }
        None => {}
    }
}

/// `places`: where it can go, the first one by a double-click; `group`: a favorite also stands in
/// the group it comes from.
fn row(ui: &mut egui::Ui, e: &Entry, playing: bool, favorite: bool, places: &[(Target, String)], group: &str, action: &mut Option<Action>) {
    let pick = Pick { chain: e.chain.clone(), name: e.name.clone() };
    let (target, to) = &places[0];
    let id = egui::Id::unique(("audio fx", &e.key, group));
    let dragged = ui.ctx().is_being_dragged(id);
    let inner = crate::panels::drag_source(ui, id, Payload::AudioFx(pick.clone()), |ui| {
        if dragged {
            theme::dragged(ui, icons::SPEAKER, &e.name);
            return (egui::Rect::NOTHING, egui::Rect::NOTHING);
        }
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW), Sense::hover());
        let play = egui::Rect::from_min_size(rect.min, vec2(24.0, rect.height()));
        let (painter, hot) = (ui.painter_at(rect), ui.rect_contains_pointer(rect));
        if hot || playing {
            painter.rect_filled(rect, theme::ROUND, theme::RAISED);
        }
        let color = if playing { theme::MARK } else if ui.rect_contains_pointer(play) { theme::BRIGHT } else if hot { theme::TEXT } else { theme::FAINT };
        painter.text(play.center(), Align2::CENTER_CENTER, if playing { icons::STOP } else { icons::PLAY }, theme::font(11.5), color);
        let color = if hot || playing { theme::BRIGHT } else { theme::TEXT };
        let name = theme::cut(&painter, &e.name, theme::font(theme::BODY), color, rect.width() - 80.0);
        painter.galley(pos2(play.right() + 2.0, rect.center().y - name.size().y / 2.0), name, color);
        if e.chain.len() > 1 {
            painter.text(rect.right_center() - vec2(26.0, 0.0), Align2::RIGHT_CENTER, format!("×{}", e.chain.len()), theme::font(theme::SMALL), theme::FAINT);
        }
        let star = egui::Rect::from_min_max(pos2(rect.right() - 22.0, rect.top()), rect.max);
        if favorite || hot {
            let color = if favorite { theme::MARK } else if ui.rect_contains_pointer(star) { theme::BRIGHT } else { theme::DIM };
            painter.text(star.center(), Align2::CENTER_CENTER, if favorite { icons::STAR } else { icons::STAR_OUTLINE }, theme::font(12.5), color);
        }
        (play, star)
    });
    let ((play, star), resp) = (inner.inner, inner.response);
    let on = |zone: egui::Rect| resp.interact_pointer_pos().or(resp.hover_pos()).is_some_and(|p| zone.contains(p));
    let (on_play, on_star) = (on(play), on(star));
    if on_play && rveg_plugins::is_plugin(&e.key) {
        // It takes a moment to be ready.
        rveg_plugins::get_ready(std::iter::once(e.key.as_str()));
    }
    let star_text = if favorite { tr!("Remove from favorites") } else { tr!("Add to favorites") };
    if resp.clicked() && on_play {
        *action = Some(Action::Listen(e.key.clone(), pick.clone()));
    } else if resp.clicked() && on_star {
        *action = Some(Action::Favorite(e.key.clone()));
    } else if resp.double_clicked() && !on_play && !on_star {
        *action = Some(Action::Apply(target.clone(), pick.clone()));
    }
    if dragged {
        return;
    }
    let resp = resp.on_hover_text(match (on_play, playing) {
        (true, true) => tr!("Stop listening").to_owned(),
        (true, false) => tr!("Listen: {target} through it, for a few seconds, without changing anything", target = to),
        _ if on_star => star_text.to_owned(),
        _ => format!("{}\n\n{}", e.hover, tr!("Double-click: add it to {target}", target = to)),
    });
    resp.context_menu(|ui| {
        for (target, name) in places {
            if ui.button(tr!("Add it to {target}", target = name)).clicked() {
                *action = Some(Action::Apply(target.clone(), pick.clone()));
                ui.close();
            }
        }
        ui.separator();
        if ui.button(star_text).clicked() {
            *action = Some(Action::Favorite(e.key.clone()));
            ui.close();
        }
        if e.own && ui.button(tr!("Delete preset")).clicked() {
            *action = Some(Action::Delete(e.name.clone()));
            ui.close();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::{AudioTrack, edit::Kind};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Two audio tracks, a clip on each (1 s … 4 s and 2 s … 5 s).
    fn project() -> (Project, Id, Id) {
        let mut p = Project::new(ProjectSettings::default());
        let tone = p.add_media("Tone", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("length", 10.0.into())])) });
        let (a, b) = (p.new_id(), p.new_id());
        p.add_audio_track("A1").add(AudioEvent::new(a, tone, s(1.0), s(3.0)));
        p.add_audio_track("A2").add(AudioEvent::new(b, tone, s(2.0), s(3.0)));
        (p, a, b)
    }

    fn robot() -> Vec<PluginRef> {
        AUDIO_PRESETS.iter().find(|p| p.id == "apreset.robot").expect("robot").plugins()
    }

    #[test]
    fn effects_go_to_clips_tracks_or_the_master() {
        let (mut p, a, _) = project();
        let chain = robot();
        add_to(&mut p, &Target::Clips(vec![a]), &chain);
        assert_eq!(edit::audio_event(&p, a).map(|e| e.fx.len()), Some(2));
        let track = p.audio_tracks[1].id;
        add_to(&mut p, &Target::Track(track), &chain[..1]);
        assert_eq!(p.audio_tracks[1].fx.len(), 1);
        add_to(&mut p, &Target::Master, &chain[..1]);
        assert_eq!(p.master_fx.len(), 1);
    }

    #[test]
    fn listening_to_a_clip_keeps_only_it_from_the_cursor() {
        let (mut p, a, b) = project();
        p.audio_tracks[0].muted = true;
        let chain = robot();
        let (q, from, until) = audition(&p, &Target::Clips(vec![a]), &chain, s(2.5)).expect("audible");
        assert_eq!((from, until), (s(2.5), s(4.0)), "from the cursor to the clip's end");
        assert!(edit::audio_event(&q, b).is_none() && !q.audio_tracks[0].muted);
        assert_eq!(edit::audio_event(&q, a).map(|e| e.fx.len()), Some(2));
        assert!(edit::audio_event(&p, a).is_some_and(|e| e.fx.is_empty()), "the project is untouched");
        // The cursor outside the clip: from its start.
        let (_, from, _) = audition(&p, &Target::Clips(vec![a]), &chain, s(8.0)).expect("audible");
        assert_eq!(from, s(1.0));
        // A track: only it; the master: everything, but nothing after the clips.
        let (q, ..) = audition(&p, &Target::Track(p.audio_tracks[1].id), &chain, s(0.0)).expect("audible");
        assert_eq!(q.audio_tracks.len(), 1);
        assert!(audition(&p, &Target::Master, &chain, s(7.0)).is_none());
        let (q, rt) = demo(&chain);
        assert!(rt.has_audio(q.audio_tracks[0].events[0].media));
    }

    #[test]
    fn favorites_come_first_then_the_users_presets_and_the_search_finds_them() {
        let (p, a, _) = project();
        let mut st = State::new(rveg_engine::Document::new(p));
        st.audio_library.shelf.load();
        let titles = |st: &State| shown(st).into_iter().map(|(t, e)| (t, e.len())).collect::<Vec<_>>();
        let before = titles(&st);
        assert!(before.iter().all(|(t, n)| *n > 0 && t != "My presets"), "nothing of the user's yet");
        st.audio_library.shelf.add_preset("Été chaud", &robot());
        for key in ["rveg.reverb", "user:Été chaud", "apreset.robot", "gone"] {
            st.audio_library.shelf.toggle_favorite(key);
        }
        let list = shown(&st);
        assert_eq!(list[0].1.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(), ["rveg.reverb", "user:Été chaud", "apreset.robot"], "in the order they were chosen");
        assert_eq!((list[1].0.as_str(), list[1].1.len(), list.len()), ("My presets", 1, before.len() + 2));
        // Without the accents, by its name or by an effect it is made of; no favorites group then.
        st.audio_library.search = "ete CH".into();
        assert_eq!(titles(&st), [("My presets".to_owned(), 1)]);
        st.audio_library.search = "ring mod".into();
        assert!(shown(&st).iter().flat_map(|(_, e)| e).any(|e| e.own));
        // Applied as any other.
        st.selection = vec![a];
        apply_key(&mut st, "user:Été chaud");
        assert_eq!(edit::audio_event(&st.doc.project, a).map(|e| e.fx.clone()), Some(robot()));
        st.audio_library.shelf.remove_preset("Été chaud");
        st.audio_library.search.clear();
        assert_eq!(shown(&st)[0].1.len(), 2);
    }

    #[test]
    fn a_double_click_goes_to_the_selection_then_the_clip_at_the_cursor() {
        let (p, a, b) = project();
        let mut st = State::new(rveg_engine::Document::new(p));
        st.selection = vec![b];
        assert_eq!(target(&st), Target::Clips(vec![b]));
        st.selection.clear();
        st.selected_track = Some((Kind::Audio, 1));
        assert_eq!(target(&st), Target::Track(st.doc.project.audio_tracks[1].id));
        st.selected_track = None;
        // A bus: all that goes to it, but for what is muted before it.
        let (first, second) = (st.doc.project.audio_tracks[0].id, st.doc.project.audio_tracks[1].id);
        crate::buses_ui::send(&mut st, &[first, second], crate::buses_ui::To::New);
        let bus = st.selected_bus.unwrap();
        assert_eq!(target(&st), Target::Bus(bus));
        crate::buses_ui::toggle(&mut st, bus, false, false);
        let (q, ..) = audition(&st.doc.project, &Target::Bus(bus), &robot(), s(1.5)).expect("heard");
        assert_eq!((q.audio_tracks.len(), q.buses[0].fx.len(), q.buses[0].muted), (2, 2, false));
        // One that the first bus goes to, then one that only gets a part of it: all that comes to them.
        crate::buses_ui::send(&mut st, &[bus], crate::buses_ui::To::New);
        let group = st.selected_bus.unwrap();
        crate::buses_ui::part(&mut st, &[first], crate::buses_ui::Part::New);
        let aside = st.selected_bus.unwrap();
        let (q, ..) = audition(&st.doc.project, &Target::Bus(group), &robot(), s(1.5)).expect("heard");
        assert_eq!((q.audio_tracks.len(), q.bus(group).unwrap().fx.len()), (2, 2));
        let (q, ..) = audition(&st.doc.project, &Target::Bus(aside), &robot(), s(1.5)).expect("heard");
        assert_eq!((q.audio_tracks.iter().map(|t| t.id).collect::<Vec<_>>(), q.heard_buses().len()), (vec![first], 3), "the sound with its reverb");
        for id in [aside, group] {
            crate::buses_ui::remove(&mut st, id);
        }
        crate::buses_ui::remove(&mut st, bus);
        st.cursor = s(1.5);
        assert_eq!(target(&st), Target::Clips(vec![a]));
        st.cursor = s(9.0);
        assert_eq!(target(&st), Target::Master);
        apply(&mut st, &Target::Clips(vec![a]), &Pick { chain: robot(), name: "Robot".into() });
        assert_eq!(st.fx_target, Some(FxTarget::AudioEvent(a)));
        let _: Option<&AudioTrack> = None;
    }
}
