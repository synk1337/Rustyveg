//! The audio plug-ins of others in a project ([`rveg_plugins`]): those it uses, those that are not on this
//! computer, and how they are named and set.

use std::time::Instant;

use rveg_core::i18n::tr;
use rveg_core::params::{any_steps, defaults};
use rveg_core::{ParamKind, ParamSpec, ParamValue, PluginInfo, PluginRef, tr, trn};
use rveg_plugins::{Format, Found, is_plugin};

use crate::model::{Id, Project};
use crate::registry::Registry;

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

/// Whether what an effect has on or off, or chosen in a list, is animated: in a sound or in a picture.
pub fn switches_move(p: &Project) -> bool {
    let tracks = p.each_timeline().flat_map(|t| t.video).flat_map(|t| t.fx.iter().chain(t.events.iter().flat_map(|e| &e.fx)));
    let whole = p.video_output_fx.iter().chain(p.timelines.iter().flat_map(|t| &t.video_output_fx));
    effects(p, |_| true).chain(tracks).chain(whole).any(|fx| {
        fx.params.values().any(|v| matches!(v, ParamValue::Float(_))) && Registry::known().info(&fx.plugin).is_some_and(|i| any_steps(i.params, &fx.params))
    })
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

/// The names of those that the timeline that is open is heard without: they are not on this computer.
pub fn unheard(p: &Project) -> Vec<&str> {
    let heard = p.shown_in(p.open_timeline);
    missing(inside(p, move |t| heard.contains(&t))).into_iter().map(called).collect()
}

/// Said before a sound is made without them.
pub fn warning(p: &Project) -> Option<String> {
    let absent = unheard(p);
    (!absent.is_empty()).then(|| trn!("{names} is not on this computer: the sound will be made without it", "{names} are not on this computer: the sound will be made without them", absent.len(), names = absent.join(", ")))
}

/// A plug-in of this computer that goes by the same name as one that is not here: the same, most likely, in the other
/// format, or in another version that says it is another one.
pub fn twin(fx: &PluginRef) -> Option<&'static Found> {
    let name = fx.name.trim();
    let same = |f: &&Found| !name.is_empty() && f.info.name.trim().eq_ignore_ascii_case(name);
    let all = rveg_plugins::all();
    let mine = |f: &&&'static Found| fx.plugin.starts_with(f.format.prefix());
    all.iter().filter(|f| same(f)).find(mine).or_else(|| all.iter().find(|f| same(f))).copied()
}

/// `by` in the place of `fx`, that is not here, with the settings that both have: most makers call them by the same
/// numbers in the two formats. What it keeps in its own way is not read by the other one. Also how many were kept.
fn in_place_of(fx: &PluginRef, by: &'static Found) -> (PluginRef, usize) {
    // In VST3 a number goes from 0 to 1. In CLAP it goes from and to what the plug-in says: the one that is not here
    // cannot say it any more.
    let from = |min: f32, max: f32| if fx.plugin.starts_with(Format::Vst3.prefix()) { Some((0.0, 1.0)) } else { (by.format == Format::Clap).then_some((min, max)) };
    let carried = |v: &ParamValue, spec: &ParamSpec| match (v, &spec.kind) {
        (ParamValue::Float(env), ParamKind::Float { min, max, .. }) => {
            let (a, b) = from(*min, *max)?;
            let mut env = env.clone();
            env.each_scaled(f64::from((max - min) / (b - a)), |v| *v = (min + (max - min) * (*v - a) / (b - a)).clamp(*min, *max));
            Some(ParamValue::Float(env))
        }
        // Places in a list, that change.
        (ParamValue::Float(env), _) if env.is_animated() && env.keys().iter().all(|k| k.value >= 0.0 && k.value < spec.steps().unwrap_or(0) as f32) => Some(v.clone()),
        (ParamValue::Toggle(_), ParamKind::Toggle { .. }) => Some(v.clone()),
        (ParamValue::Choice(k), ParamKind::Choice { options, .. }) if (*k as usize) < options.len() => Some(v.clone()),
        _ => None,
    };
    let params = &by.info.params;
    let kept: rveg_core::ParamValues = fx.params.iter().filter_map(|(id, v)| Some((id.clone(), carried(v, params.iter().find(|s| s.id == id)?)?))).collect();
    let n = kept.len();
    (PluginRef { enabled: fx.enabled, params: kept, ..fresh(&by.info) }, n)
}

/// Puts `by` everywhere in the project in the place of the plug-in `id`, that is not here. Returns how many of its
/// settings were kept, of how many.
pub fn replace(p: &mut Project, id: &str, by: &'static Found) -> (usize, usize) {
    let mut count = (0, 0);
    p.each_timeline_mut(|p| {
        let clips = p.audio_tracks.iter_mut().flat_map(|t| t.fx.iter_mut().chain(t.events.iter_mut().flat_map(|e| &mut e.fx)));
        for fx in clips.chain(p.buses.iter_mut().flat_map(|b| &mut b.fx)).chain(&mut p.master_fx).filter(|fx| fx.plugin == id) {
            let (new, kept) = in_place_of(fx, by);
            count = (count.0 + kept, count.1 + fx.params.len());
            *fx = new;
        }
    });
    count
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

/// What is to be said of the plug-ins once a sound was made: those that were not there, and those that failed
/// since `started`.
pub fn told_since(p: &Project, started: Instant) -> Vec<String> {
    let mut said = Vec::new();
    let absent = unheard(p);
    if !absent.is_empty() {
        said.push(trn!("this plug-in is not on this computer, the sound was made without it: {names}", "these plug-ins are not on this computer, the sound was made without them: {names}", absent.len(), names = absent.join(", ")));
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
        said.push(trn!("this plug-in fell on the way and was started again, listen to the result: {names}", "these plug-ins fell on the way and were started again, listen to the result: {names}", restarted.len(), names = restarted.join(", ")));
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
    fn an_older_version_is_told_that_it_cannot_read_a_switch_that_moves() {
        let version = |p: &Project| serde_json::from_str::<serde_json::Value>(&crate::document::to_json(p)).unwrap()["version"].as_u64().unwrap();
        let moving = || ParamValue::Float(rveg_core::Envelope::from_keys([0.0, 1.0].map(|t| rveg_core::Keyframe::at(t, t as f32, rveg_core::Curve::Hold))));
        let with = |id: &str| PluginRef::new(id, rveg_core::params::values([("invert_left", moving()), ("remove", moving()), ("amount", moving())]));
        let p = Project { master_fx: vec![with("rveg.gain")], video_output_fx: vec![with("rveg.invert")], ..Default::default() };
        assert_eq!((switches_move(&p), version(&p)), (false, 1), "numbers always could");
        for sound in [true, false] {
            let mut p = p.clone();
            if sound { p.master_fx.push(with("rveg.stereo")) } else { p.video_output_fx.push(with("rveg.luma_key")) }
            assert_eq!((switches_move(&p), version(&p)), (true, 9));
        }
    }

    #[test]
    fn another_one_of_the_same_name_takes_the_place_of_one_that_is_not_here() {
        let setting = |id: u32, min: f64, max: f64, choices: &[&str]| serde_json::json!({ "id": id, "name": id.to_string(), "group": "", "unit": "", "min": min, "max": max, "default": min, "steps": choices.len().saturating_sub(1), "choices": choices });
        let card = |settings: serde_json::Value| serde_json::json!({ "key": "wide", "name": "Wide", "vendor": "", "version": "", "kinds": [], "settings": settings, "window": false });
        let library = |path: &str, card: serde_json::Value| serde_json::json!({ "path": path, "stamp": [0, 0], "cards": [card], "troubles": [] });
        let three = ["A", "B", "C"];
        let libraries = [library("nowhere/wide.clap", card(serde_json::json!([setting(1, -60.0, 20.0, &[]), setting(2, 0.0, 1.0, &["Off", "On"]), setting(3, 0.0, 2.0, &three), setting(4, 0.0, 9.0, &[])])))];
        rveg_plugins::publish(&serde_json::from_value(serde_json::json!({ "version": 0, "folders": [], "libraries": libraries })).unwrap());
        let moving = |a: f32, b: f32| ParamValue::Float(rveg_core::Envelope::from_keys([(0.0, a), (1.0, b)].map(|(t, v)| rveg_core::Keyframe::at(t, v, rveg_core::Curve::Hold))));
        let fx = |id: &str| PluginRef {
            name: "wide ".into(),
            enabled: false,
            state: Some(rveg_core::Chunk::new(vec![1])),
            ..PluginRef::new(id, rveg_core::params::values([("1", moving(0.25, 1.0)), ("2", true.into()), ("3", moving(2.0, 0.0)), ("77", 0.5.into())]))
        };
        let mut p = Project { master_fx: vec![fx("vst3:gone"), fx("vst3:other")], ..Default::default() };
        let another = timelines::add(&mut p, "Another");
        assert!(p.go_to(another));
        p.audio_tracks[0].fx.push(fx("vst3:gone"));
        let twin = twin(&p.audio_tracks[0].fx[0]).unwrap();
        assert_eq!(twin.info.id, "clap:wide");
        assert_eq!(replace(&mut p, "vst3:gone", twin), (6, 8));
        let new = &p.audio_tracks[0].fx[0];
        assert_eq!((new.plugin.as_str(), new.name.as_str(), new.enabled, &new.state), ("clap:wide", "Wide", false, &None));
        assert_eq!(new.params, rveg_core::params::values([("1", moving(-40.0, 20.0)), ("2", true.into()), ("3", moving(2.0, 0.0))]));
        assert_eq!(p.timelines[0].master_fx[0], *new);
        assert_eq!(p.timelines[0].master_fx[1].plugin, "vst3:other");
        // One of CLAP does not say how far its numbers went, to one of VST3; within CLAP they are the same.
        let other = in_place_of(&PluginRef { params: rveg_core::params::values([("4", 12.0.into()), ("3", ParamValue::Choice(5))]), ..fx("clap:gone") }, twin);
        assert_eq!((other.0.params, other.1), (rveg_core::params::values([("4", 9.0.into())]), 1));
        rveg_plugins::publish(&Default::default());
        assert!(super::twin(&fx("vst3:gone")).is_none());
    }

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
        assert!(told.len() == 1 && told[0].ends_with(": clap:three"), "{told:?}");
        let there = p.timelines[0].media;
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, there, Time::ZERO, Time::from_seconds(1.0)));
        let told = told_since(&p, Instant::now());
        assert!(told.len() == 1 && ["One", "Two"].iter().all(|name| told[0].contains(name)), "{told:?}");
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
