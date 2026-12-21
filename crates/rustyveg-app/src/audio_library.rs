//! Audio FX library: ready-made presets (dialogue, voice changer, radio & phone, rooms & echoes,
//! music) and every audio effect by category, with a search field and a sentence on each.
//!
//! ▶ listens before applying: the clip, the track or the whole mix plays at the cursor for a few
//! seconds through the effect, on a second output, without changing the project (a demo tune
//! when there is nothing to hear there). Dragging an entry onto an audio clip, an audio track,
//! or outside the tracks (master bus) applies it there; double-clicking applies it to
//! [`target`]: the selected audio clips, the selected audio track, the audio clip at the
//! cursor, or else the master bus.

use std::sync::Arc;

use eframe::egui::{self, Color32, RichText};
use rveg_audio::presets::{AUDIO_PRESETS, PRESET_CATEGORIES, about};
use rveg_core::i18n::{n_, tr};
use rveg_core::params::values;
use rveg_core::{PluginRef, Time, tr, trn};
use rveg_engine::edit::{self, Kind};
use rveg_engine::{AudioEvent, Id, MediaSource, Project, ProjectSettings, Runtime};

use crate::app::{FxTarget, Payload, State};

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
    Master,
}

/// The library's own state: the search.
#[derive(Default)]
pub struct AudioLibrary {
    search: String,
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

/// Where a double-click applies: the selected audio clips, the selected audio track, the audio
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
        Target::Master => n_("Add master effect"),
    };
    st.doc.edit(label, |p| add_to(p, target, &pick.chain));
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
        Target::Master => {
            st.fx_target = Some(FxTarget::Master);
            tr!("“{name}” added to the master bus", name = name)
        }
    };
}

/// What ▶ plays: a copy of the project with `chain` added to `target`, keeping only what the
/// target hears (its clips, or its track), from the cursor (or the clip's start) for
/// [`LISTEN`] seconds. `None` when there is nothing to hear there.
pub fn audition(p: &Project, target: &Target, chain: &[PluginRef], cursor: Time) -> Option<(Project, Time, Time)> {
    let mut q = p.clone();
    let listen = Time::from_seconds(LISTEN);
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
        Target::Master => {
            add_to(&mut q, target, chain);
            (cursor, cursor + listen)
        }
    };
    let solo = q.audio_tracks.iter().any(|t| t.solo);
    let audible = q.audio_tracks.iter().filter(|t| t.plays(solo)).flat_map(|t| &t.events).any(|e| e.start < until && e.end() > from);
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
    let (project, rt, from, until) = match audition(&st.doc.project, target, &pick.chain, st.cursor) {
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
}

enum Action {
    Apply(Pick),
    Listen(String, Pick),
}

/// Content of the "Audio FX" tab.
pub fn show(ui: &mut egui::Ui, st: &mut State) {
    let target = target(st);
    let to = target_name(&st.doc.project, &target);
    ui.add(egui::TextEdit::singleline(&mut st.audio_library.search).hint_text(tr!("🔍 Search an effect or a preset")).desired_width(f32::INFINITY));
    ui.label(RichText::new(tr!("Double-click: add to {target} · ▶: listen first · or drag onto a clip, a track, or outside the tracks for the master bus", target = to)).size(11.5).color(Color32::GRAY));
    ui.add_space(4.0);

    let query = st.audio_library.search.trim().to_lowercase();
    let found = |texts: &[&str]| query.is_empty() || texts.iter().any(|t| t.to_lowercase().contains(&query));
    let infos: Vec<_> = st.rt.registry.audio_fx.iter().map(|f| f.info()).collect();
    let fx_name = |id: &str| infos.iter().find(|i| i.id == id).map_or(id.to_owned(), |i| tr(i.name).to_owned());
    let mut sections: Vec<(String, Vec<Entry>)> = Vec::new();
    for cat in PRESET_CATEGORIES {
        let entries: Vec<Entry> = AUDIO_PRESETS
            .iter()
            // A preset is also found by the effects it is made of.
            .filter(|p| p.category == cat && (found(&[tr(p.name), tr(cat), p.name]) || p.chain.iter().any(|(id, _)| found(&[&fx_name(id)]))))
            .map(|p| Entry {
                key: p.id.to_owned(),
                name: tr(p.name).to_owned(),
                hover: format!("{}\n{}", tr(p.name), p.chain.iter().map(|(id, _)| fx_name(id)).collect::<Vec<_>>().join(" → ")),
                chain: p.plugins(),
            })
            .collect();
        if !entries.is_empty() {
            sections.push((tr!("Presets · {name}", name = tr(cat)), entries));
        }
    }
    let mut categories: Vec<&str> = Vec::new();
    for info in &infos {
        if !categories.contains(&info.category) {
            categories.push(info.category);
        }
    }
    for cat in categories {
        let entries: Vec<Entry> = infos
            .iter()
            .filter(|i| i.category == cat)
            .filter(|i| found(&[tr(i.name), tr(cat), i.name, about(i.id).map_or("", tr)]))
            .map(|i| Entry {
                key: i.id.to_owned(),
                name: tr(i.name).to_owned(),
                hover: format!("{}\n{}", tr(i.name), about(i.id).map_or("", tr)),
                chain: vec![PluginRef::with_defaults(i)],
            })
            .collect();
        if !entries.is_empty() {
            sections.push((tr(cat).to_owned(), entries));
        }
    }
    if sections.is_empty() {
        ui.label(RichText::new(tr!("Nothing found")).color(Color32::GRAY));
        return;
    }

    let playing = st.audition.as_ref().map(|a| a.key.clone());
    let mut action = None;
    for (title, entries) in &sections {
        ui.label(RichText::new(title).strong().color(Color32::from_rgb(150, 170, 220)));
        for e in entries {
            row(ui, e, playing.as_deref() == Some(e.key.as_str()), &to, &mut action);
        }
        ui.add_space(4.0);
    }
    match action {
        Some(Action::Apply(pick)) => apply(st, &target, &pick),
        Some(Action::Listen(key, pick)) => listen(st, &key, &target, &pick),
        None => {}
    }
}

fn row(ui: &mut egui::Ui, e: &Entry, playing: bool, to: &str, action: &mut Option<Action>) {
    let pick = Pick { chain: e.chain.clone(), name: e.name.clone() };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let icon = if playing { RichText::new("■").color(Color32::from_rgb(255, 196, 90)) } else { RichText::new("▶") };
        let hint = if playing { tr!("Stop listening").to_owned() } else { tr!("Listen: {target} through it, for a few seconds, without changing anything", target = to) };
        if ui.add(egui::Button::new(icon.size(11.0)).small().selected(playing)).on_hover_text(hint).clicked() {
            *action = Some(Action::Listen(e.key.clone(), pick.clone()));
        }
        let id = egui::Id::unique(("audio fx", &e.key));
        let resp = ui
            .dnd_drag_source(id, Payload::AudioFx(pick.clone()), |ui| {
                let text = if e.chain.len() > 1 { format!("{}  ×{}", e.name, e.chain.len()) } else { e.name.clone() };
                ui.add(egui::Label::new(text).selectable(false));
            })
            .response;
        if resp.double_clicked() {
            *action = Some(Action::Apply(pick));
        }
        resp.on_hover_text(format!("{}\n\n{}", e.hover, tr!("Double-click: add it to {target}", target = to)));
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
    fn a_double_click_goes_to_the_selection_then_the_clip_at_the_cursor() {
        let (p, a, b) = project();
        let mut st = State::new(rveg_engine::Document::new(p));
        st.selection = vec![b];
        assert_eq!(target(&st), Target::Clips(vec![b]));
        st.selection.clear();
        st.selected_track = Some((Kind::Audio, 1));
        assert_eq!(target(&st), Target::Track(st.doc.project.audio_tracks[1].id));
        st.selected_track = None;
        st.cursor = s(1.5);
        assert_eq!(target(&st), Target::Clips(vec![a]));
        st.cursor = s(9.0);
        assert_eq!(target(&st), Target::Master);
        apply(&mut st, &Target::Clips(vec![a]), &Pick { chain: robot(), name: "Robot".into() });
        assert_eq!(st.fx_target, Some(FxTarget::AudioEvent(a)));
        let _: Option<&AudioTrack> = None;
    }
}
