//! The audio plug-ins of others in a project ([`rveg_plugins`]): those it uses, those that are not on this
//! computer, and how they are named and set.

use std::time::Instant;

use rveg_core::i18n::tr;
use rveg_core::params::defaults;
use rveg_core::{PluginInfo, PluginRef, tr, trn};
use rveg_plugins::is_plugin;

use crate::model::{Id, Project};

/// The audio effects of the timeline that is open, and of the others for which `also` says so.
fn effects<'a>(p: &'a Project, also: impl Fn(Id) -> bool + 'a) -> impl Iterator<Item = &'a PluginRef> {
    let open = (&p.audio_tracks, &p.buses, &p.master_fx);
    let others = p.timelines.iter().filter(move |t| also(t.media)).map(|t| (&t.audio_tracks, &t.buses, &t.master_fx));
    std::iter::once(open).chain(others).flat_map(|(tracks, buses, master)| {
        let clips = tracks.iter().flat_map(|t| t.fx.iter().chain(t.events.iter().flat_map(|e| &e.fx)));
        clips.chain(buses.iter().flat_map(|b| &b.fx)).chain(master)
    })
}

/// Whether one of them keeps more than its settings ([`PluginRef::state`]).
pub fn keep_more(p: &Project) -> bool {
    effects(p, |_| true).any(|fx| fx.state.is_some())
}

/// The plug-ins of others in the timeline that is open, and in the others for which `also` says so. Each one
/// once; those that are bypassed are left out.
fn inside<'a>(p: &'a Project, also: impl Fn(Id) -> bool + 'a) -> Vec<&'a PluginRef> {
    let mut all: Vec<&PluginRef> = Vec::new();
    for fx in effects(p, also).filter(|fx| fx.enabled && is_plugin(&fx.plugin)) {
        if all.iter().all(|a| a.plugin != fx.plugin) {
            all.push(fx);
        }
    }
    all
}

/// The plug-ins of others that the project uses, in any of its timelines.
pub fn used(p: &Project) -> Vec<&PluginRef> {
    inside(p, |_| true)
}

/// Those that are not on this computer.
pub fn missing(mut all: Vec<&PluginRef>) -> Vec<&PluginRef> {
    all.retain(|fx| rveg_plugins::found(&fx.plugin).is_none());
    all
}

/// An effect just added to a chain. A plug-in of others keeps only what is changed in it: it knows how it
/// starts, and it may have thousands of settings. Its name comes along, for a computer that does not have it.
pub fn fresh(info: &'static PluginInfo) -> PluginRef {
    if is_plugin(info.id) { PluginRef { name: info.name.to_owned(), ..PluginRef::new(info.id, Default::default()) } } else { PluginRef::with_defaults(info) }
}

/// Whether all its settings are as they are at first.
pub fn untouched(fx: &PluginRef, info: &PluginInfo) -> bool {
    fx.state.is_none() && fx.params.iter().all(|(id, v)| info.params.iter().find(|s| s.id == id).is_none_or(|s| s.default_value() == *v))
}

/// All its settings as they are at first.
pub fn reset(fx: &mut PluginRef, info: &PluginInfo) {
    fx.state = None;
    fx.params = if is_plugin(info.id) { Default::default() } else { defaults(info.params) };
}

/// What an effect is called: a plug-in of others keeps the name it gave itself, in every language.
pub fn name_of(info: &'static PluginInfo) -> &'static str {
    word_of(info.id, info.name)
}

/// A word of the effect `id` (a setting, a choice), in the language of the interface if it is one of ours.
pub fn word_of(id: &str, word: &'static str) -> &'static str {
    if is_plugin(id) { word } else { tr(word) }
}

/// The name of an effect of a project, here or not.
pub fn called(fx: &PluginRef) -> &str {
    if fx.name.is_empty() { &fx.plugin } else { &fx.name }
}

fn quoted(names: &[&str]) -> String {
    names.iter().map(|n| format!("“{n}”")).collect::<Vec<_>>().join(", ")
}

/// What is to be said of the plug-ins once a sound was made: those that were not there, and those that failed
/// since `started`.
pub fn told_since(p: &Project, started: Instant) -> Vec<String> {
    let mut said = Vec::new();
    let heard = p.shown_in(p.open_timeline);
    let absent: Vec<&str> = missing(inside(p, |t| heard.contains(&t))).into_iter().map(called).collect();
    if !absent.is_empty() {
        said.push(trn!("this plug-in is not on this computer, the sound was made without it: {names}", "these plug-ins are not on this computer, the sound was made without them: {names}", absent.len(), names = quoted(&absent)));
    }
    let events = rveg_plugins::troubles_since(started);
    let (mut given_up, mut restarted): (Vec<&str>, Vec<&str>) = Default::default();
    for e in events.iter().filter(|e| e.out) {
        if !given_up.contains(&e.name) {
            given_up.push(e.name);
            said.push(tr!("the plug-in “{name}” failed, the sound was made without it: {why}", name = e.name, why = e.why));
        }
    }
    for e in events.iter().filter(|e| !e.out && !given_up.contains(&e.name)) {
        if !restarted.contains(&e.name) {
            restarted.push(e.name);
        }
    }
    if !restarted.is_empty() {
        said.push(trn!("this plug-in fell on the way and was started again, listen to the result: {names}", "these plug-ins fell on the way and were started again, listen to the result: {names}", restarted.len(), names = quoted(&restarted)));
    }
    said
}

#[cfg(test)]
mod tests {
    use rveg_core::Time;

    use super::*;
    use crate::model::{AudioEvent, MediaSource};
    use crate::timelines;

    #[test]
    fn the_plug_ins_of_every_timeline_are_found_once() {
        let mut p = Project::default();
        let sound = p.add_media("Sound", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        let id = p.new_id();
        let plugin = |id: &str, name: &str| PluginRef { name: name.into(), ..PluginRef::new(id, Default::default()) };
        let mut e = AudioEvent::new(id, sound, Time::ZERO, Time::from_seconds(1.0));
        e.fx = vec![plugin("clap:some.one", "One"), PluginRef::new("rveg.reverb", Default::default())];
        p.add_audio_track("A1").add(e);
        p.master_fx = vec![plugin("vst3:0123", "Two"), plugin("clap:some.one", "One"), PluginRef { enabled: false, ..plugin("clap:off", "Off") }];
        let another = timelines::add(&mut p, "Another");
        assert!(p.go_to(another));
        p.audio_tracks[0].fx.push(plugin("clap:three", ""));
        assert_eq!(p.timelines.len(), 1);
        let names = |all: Vec<&PluginRef>| {
            let mut names: Vec<String> = all.into_iter().map(|fx| called(fx).to_owned()).collect();
            names.sort();
            names
        };
        assert_eq!(names(used(&p)), ["One", "Two", "clap:three"]);
        // None of them is on this computer.
        assert_eq!(names(missing(used(&p))), ["One", "Two", "clap:three"]);
        let told = told_since(&p, Instant::now());
        // That of a timeline that is not heard here does not count.
        assert!(told.len() == 1 && told[0].contains("“clap:three”") && !told[0].contains("“One”"), "{told:?}");
        let there = p.timelines[0].media;
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, there, Time::ZERO, Time::from_seconds(1.0)));
        let told = told_since(&p, Instant::now());
        assert!(told.len() == 1 && told[0].contains("“One”") && told[0].contains("“Two”"), "{told:?}");
        // Read back with its name.
        let text = serde_json::to_string(&p.audio_tracks[0].fx).unwrap();
        assert!(!text.contains("name"), "nothing is written for those without one: {text}");
        assert_eq!(serde_json::from_str::<Vec<PluginRef>>(&serde_json::to_string(&p.master_fx).unwrap()).unwrap(), p.master_fx);
    }

    #[test]
    fn our_effects_keep_all_their_settings() {
        let registry = crate::Registry::builtin();
        let info = registry.info("rveg.compressor").unwrap();
        let mut fx = fresh(info);
        assert!(fx.name.is_empty() && fx.params == defaults(info.params) && untouched(&fx, info));
        fx.params.insert("ratio".into(), 7.0.into());
        assert!(!untouched(&fx, info));
        reset(&mut fx, info);
        assert_eq!(fx, fresh(info));
    }
}
