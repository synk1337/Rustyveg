//! The keyframes of an effect chain, at the bottom of the Effects panel: a timeline
//! ([`crate::keys_view`]) with a lane for each animated setting, all effects together, and for each
//! animated window of their masks. A setting gets its lane when its keyframe button is pressed.

use std::collections::HashMap;

use eframe::egui;
use rveg_core::i18n::{self, n_};
use rveg_core::window::Window;
use rveg_core::{ParamKind, ParamSpec, ParamValue, PluginRef, Time, tr};
use rveg_engine::plugins::{name_of, word_of};
use rveg_engine::{Project, Registry, edit};
use rveg_video::flare;
use rveg_video::fx::MIX;

use crate::app::{FxTarget, State};
use crate::curves::What;
use crate::keys_clip::{self, Place, Setting};
use crate::keys_view::{Keys, KeysView, Lane, Picked, Press, StepKeys, Steps, Timed, WindowKeys, without};
use crate::{icons, theme};

type Chain = Vec<PluginRef>;

/// The header column (px): an effect's name over its setting's.
const HEAD_W: f32 = 136.0;
/// Lanes seen at once, as the panel is low or tall: beyond, they scroll.
const SEEN: std::ops::RangeInclusive<usize> = 2..=6;
/// What the settings above keep before more lanes show (px).
const SETTINGS: f32 = 190.0;

/// The chain of `target`, video or audio, to change it.
pub fn chain_mut(p: &mut Project, target: FxTarget) -> Option<&mut Chain> {
    match target {
        FxTarget::AudioEvent(id) => Some(&mut edit::audio_event_mut(p, id)?.fx),
        FxTarget::AudioTrack(id) => Some(&mut p.audio_tracks.iter_mut().find(|t| t.id == id)?.fx),
        FxTarget::Bus(id) => Some(&mut p.bus_mut(id)?.fx),
        FxTarget::Master => Some(&mut p.master_fx),
        _ => crate::fx_library::chain_of_mut(p, target),
    }
}

/// The same, to read it.
pub fn chain(p: &Project, target: FxTarget) -> Option<&Chain> {
    Some(match target {
        FxTarget::Event(id) => &edit::video_event(p, id)?.fx,
        FxTarget::AudioEvent(id) => &edit::audio_event(p, id)?.fx,
        FxTarget::VideoTrack(id) => &p.video_tracks.iter().find(|t| t.id == id)?.fx,
        FxTarget::AudioTrack(id) => &p.audio_tracks.iter().find(|t| t.id == id)?.fx,
        FxTarget::Bus(id) => &p.bus(id)?.fx,
        FxTarget::VideoOutput => &p.video_output_fx,
        FxTarget::Master => &p.master_fx,
    })
}

/// The setting `name` of the effect `fx`, as the effect declares it.
pub fn spec<'a>(registry: &'a Registry, fx: &PluginRef, name: &str) -> Option<&'a ParamSpec> {
    registry.info(&fx.plugin).and_then(|i| i.params.iter().chain([&MIX]).find(|s| s.id == name)).or_else(|| flare::element_setting(&fx.params, name).map(|s| s.1))
}

/// What moves in the effects of `target` and has something between two keyframes, and the still settings that `also`
/// says: what it is, its name and that of its effect.
pub fn moving(registry: &Registry, p: &Project, target: FxTarget, also: impl Fn(usize, &str) -> bool) -> Vec<(What, String, String)> {
    // Those never touched are not in the project yet.
    let declared = |fx: &PluginRef| registry.info(&fx.plugin).map_or(&[][..], |i| i.params);
    let wanted = |(i, fx): (usize, &PluginRef)| is_animated(fx) || fx.params.keys().any(|name| also(i, name)) || declared(fx).iter().any(|s| also(i, s.id));
    let Some(mut chain) = chain(p, target).filter(|c| c.iter().enumerate().any(wanted)).cloned() else { return Vec::new() };
    for (i, fx) in chain.iter_mut().enumerate() {
        for spec in declared(fx).iter().filter(|s| also(i, s.id)) {
            fx.params.entry(spec.id.to_owned()).or_insert_with(|| spec.default_value());
        }
        for (name, value) in &mut fx.params {
            if let ParamValue::Float(env) = value
                && !env.is_animated()
                && also(i, name)
            {
                *env = env.clone().animated();
            }
        }
    }
    lanes(registry, &mut chain).into_iter().filter(|l| l.steps.names.is_empty()).map(|l| (l.what, l.name, l.group)).collect()
}

/// When the time of `target` starts, and how long it lasts: its clip's, else the project's.
pub fn span(p: &Project, target: FxTarget) -> Option<(Time, Time)> {
    match target {
        FxTarget::Event(id) => edit::video_event(p, id).map(|e| (e.start, e.length)),
        FxTarget::AudioEvent(id) => edit::audio_event(p, id).map(|e| (e.start, e.length)),
        // An empty project still has room for keyframes.
        _ => Some((Time::ZERO, p.duration().max(Time::from_seconds(10.0)))),
    }
}

fn is_clip(target: FxTarget) -> bool {
    matches!(target, FxTarget::Event(_) | FxTarget::AudioEvent(_))
}

/// Effects of a sound: their keyframes do not need to be on frames.
fn is_sound(target: FxTarget) -> bool {
    target.is_sound()
}

fn owner(target: FxTarget) -> egui::Id {
    egui::Id::unique(("fx keys", target))
}

/// Whether the window `w` moves by keyframes.
fn moves(w: &Window) -> bool {
    w.shape.is_animated() || w.path.is_animated()
}

/// Whether some setting of the effect, or a window of its mask, has keyframes.
pub fn is_animated(fx: &PluginRef) -> bool {
    fx.params.values().any(|v| matches!(v, ParamValue::Float(e) if e.is_animated())) || fx.mask.iter().any(moves)
}

/// The lane of the setting `what` of the effect number `i`.
fn lane_id(i: usize, plugin: &str, what: &str) -> egui::Id {
    egui::Id::unique((i, plugin, what))
}

/// The keyframes `picked`, setting by setting. Those of masks are left out.
fn settings(chain: &Chain, picked: &[(egui::Id, Time)]) -> Vec<Setting> {
    let mut found = Vec::new();
    for (i, fx) in chain.iter().enumerate() {
        let nth = chain[..i].iter().filter(|f| f.plugin == fx.plugin).count();
        for (name, value) in &fx.params {
            let ParamValue::Float(env) = value else { continue };
            let id = lane_id(i, &fx.plugin, name);
            let keys: Vec<_> = env.keys().iter().filter(|k| picked.contains(&(id, k.time))).cloned().collect();
            if !keys.is_empty() {
                found.push(Setting { fx: fx.clone(), nth, name: name.clone(), keys });
            }
        }
    }
    found
}

/// Every keyframe of the chain, with its lane.
fn all_keys(registry: &Registry, chain: &mut Chain) -> Picked {
    lanes(registry, chain).iter().flat_map(|l| l.keys.keys().into_iter().map(|k| (l.id, k.0))).collect()
}

/// What the values of a setting are called in the panel, if there is nothing between two of them.
fn steps(id: &str, spec: &ParamSpec) -> Steps {
    match &spec.kind {
        ParamKind::Toggle { .. } => Steps { names: vec![tr!("Off").to_owned(), tr!("On").to_owned()], off: true },
        ParamKind::Choice { options, .. } => Steps { names: options.iter().map(|o| word_of(id, o).to_owned()).collect(), off: false },
        _ => Steps::default(),
    }
}

/// The animated settings of the chain, in the order the panel shows them.
fn lanes<'a>(registry: &Registry, chain: &'a mut Chain) -> Vec<Lane<'a>> {
    let mut found = Vec::new();
    let ids: Vec<String> = chain.iter().map(|f| f.plugin.clone()).collect();
    for (i, fx) in chain.iter_mut().enumerate() {
        let Some(info) = registry.info(&fx.plugin) else { continue };
        // The same effect twice: numbered.
        let same = |upto: usize| ids[..upto].iter().filter(|p| **p == ids[i]).count();
        let group = if same(ids.len()) > 1 { format!("{} {}", name_of(info), same(i) + 1) } else { name_of(info).to_owned() };
        let id = |what: &str| lane_id(i, &ids[i], what);
        let place = |name: &str| info.params.iter().chain([&MIX]).position(|s: &ParamSpec| s.id == name);
        // The settings of the elements of a flare come after its own.
        let elements = if fx.plugin == flare::ID { flare::elements(&fx.params) } else { Vec::new() };
        let names = flare::names(&elements);
        let of_element: HashMap<String, (usize, String)> = fx
            .params
            .keys()
            .filter_map(|name| {
                let (i, spec) = flare::element_setting(&fx.params, name)?;
                let nth = info.params.len() + 1 + i * 100 + elements.get(i)?.kind.specs().iter().position(|s| s.id == spec.id)?;
                Some((name.clone(), (nth, format!("{} · {}", names.get(i)?, i18n::tr(spec.label)))))
            })
            .collect();
        let mut settings: Vec<(usize, Lane)> = Vec::new();
        for (name, value) in &mut fx.params {
            let ParamValue::Float(env) = &*value else { continue };
            if !env.is_animated() {
                continue;
            }
            let level = Some(env.clone());
            if let Some((at, label)) = of_element.get(name) {
                let ParamValue::Float(env) = value else { continue };
                settings.push((*at, Lane { id: id(name), what: What::Setting { fx: i, name: name.clone() }, name: label.clone(), group: group.clone(), level, steps: Steps::default(), keys: Box::new(env) }));
            } else if let Some(at) = place(name) {
                let spec = info.params.get(at).unwrap_or(&MIX);
                let steps = steps(info.id, spec);
                let keys: Box<dyn Keys> = match value {
                    value if spec.steps().is_some() => Box::new(StepKeys(spec, value)),
                    ParamValue::Float(env) => Box::new(env),
                    _ => continue,
                };
                settings.push((at, Lane { id: id(name), what: What::Setting { fx: i, name: name.clone() }, name: word_of(info.id, spec.label).to_owned(), group: group.clone(), level, steps, keys }));
            }
        }
        settings.sort_by_key(|s| s.0);
        found.extend(settings.into_iter().map(|s| s.1));
        let several = fx.mask.len() > 1;
        for (k, w) in fx.mask.iter_mut().enumerate().filter(|(_, w)| moves(w)) {
            let shape = crate::masks::shape_name(w);
            let name = if several { format!("{shape} {}", k + 1) } else { shape.to_owned() };
            found.push(Lane { id: id(&format!("mask {k}")), what: What::Mask { fx: i, nth: k }, name, group: group.clone(), level: None, steps: Steps::default(), keys: Box::new(WindowKeys(w)) });
        }
    }
    found
}

/// How many settings of the chain of `target` are animated.
fn count(st: &mut State, target: FxTarget) -> usize {
    let rt = st.rt.clone();
    chain_mut(&mut st.doc.project, target).map_or(0, |chain| lanes(&rt.registry, chain).len())
}

/// The room the keyframes take at the bottom of the panel (px), and the lanes seen at once. No room
/// without any.
pub fn layout(ui: &egui::Ui, st: &mut State, target: FxTarget) -> (f32, usize) {
    let n = count(st, target);
    if n == 0 {
        return (0.0, 1);
    }
    let around = st.fx_keys_row.max(theme::ROW) + 2.0 * ui.spacing().item_spacing.y + 4.0;
    let height = |lanes: usize| KeysView::<Chain>::height(lanes, *SEEN.end()) + around;
    let most = SEEN.rev().find(|k| ui.available_height() - height(*k) >= SETTINGS).unwrap_or(*SEEN.start()).min(n);
    (height(most), most)
}

/// The keyframes of the chain of `target` and their buttons, if some settings are animated.
pub fn show(ui: &mut egui::Ui, st: &mut State, target: FxTarget, most: usize) {
    let (rt, rate, cursor) = (st.rt.clone(), st.doc.project.settings.frame_rate, st.cursor);
    let Some((start, length)) = span(&st.doc.project, target) else { return };
    let Some(mut chain) = chain_mut(&mut st.doc.project, target).cloned() else { return };
    st.shapes.load();
    let find = |c: &mut Chain| lanes(&rt.registry, c).iter().map(|l| (l.id, l.keys.keys())).collect::<Vec<_>>();
    let rows = find(&mut chain);
    let whats: Vec<(egui::Id, What)> = lanes(&rt.registry, &mut chain).into_iter().filter(|l| l.steps.names.is_empty()).map(|l| (l.id, l.what)).collect();
    if rows.is_empty() {
        return;
    }
    // On a track, keyframes can be beyond the last clip.
    let last = rows.iter().flat_map(|r| &r.1).map(|k| k.0).max().unwrap_or(Time::ZERO);
    let length = if is_clip(target) { length } else { length.max(last) };
    let local = (cursor - start).max(Time::ZERO).min(length);
    let of = Timed { owner: owner(target), value: &chain, lanes: &|c| lanes(&rt.registry, c), head: HEAD_W, most, length, local, rate, free: is_sound(target), clip: is_clip(target), paste: st.keys_clip.holds(false), shapes: st.shapes.own() };
    ui.add_space(4.0);
    let mut out = st.fx_keys.show(ui, &of, &mut |ui, spot, out| {
        if spot.key.is_none() && ui.button(tr!("Stop animating this setting")).on_hover_text(tr!("Its keyframes go away; it keeps the value it has at the cursor")).clicked() {
            let all: Vec<_> = rows.iter().filter(|r| r.0 == spot.lane).flat_map(|r| r.1.iter().map(|k| (r.0, k.0))).collect();
            out.value = Some(without(&chain, of.lanes, &all, local));
            ui.close();
        }
    });
    let mut usual = false;
    let here = |t: Time| (t - local).0.abs() <= rate.frame_duration().scale(0.5).0;
    let row = theme::flow(ui, |ui| {
        let missing = rows.iter().any(|r| !r.1.iter().any(|k| here(k.0)));
        if ui.add_enabled(missing, egui::Button::new(icons::with(icons::KEY, tr!("Keyframe at cursor")))).on_hover_text(tr!("On every animated setting, without changing it: the present look is kept here")).clicked() {
            let mut keyed = chain.clone();
            for lane in &mut lanes(&rt.registry, &mut keyed) {
                if !lane.keys.keys().iter().any(|k| here(k.0)) {
                    lane.keys.add(local);
                }
            }
            out.value = Some(keyed);
        }
        let at_cursor: Vec<_> = rows.iter().flat_map(|r| r.1.iter().filter(|k| here(k.0)).map(|k| (r.0, k.0))).collect();
        let press = st.fx_keys.buttons(ui, local, of.clip, (!at_cursor.is_empty()).then(|| tr!("Delete the keyframes at the cursor")), of.paste);
        match press {
            Some(Press::Copy) => {
                let picked = st.fx_keys.picked(of.owner).to_vec();
                out.copy = Some(if picked.is_empty() { rows.iter().flat_map(|r| r.1.iter().map(|k| (r.0, k.0))).collect() } else { picked });
            }
            Some(Press::Paste) => usual = true,
            Some(Press::Curves) => {
                let lane = st.fx_keys.picked(of.owner).first().map(|k| k.0);
                out.curves = lane.and_then(|id| whats.iter().find(|w| w.0 == id)).or(whats.first()).map(|w| w.1.clone());
            }
            _ => {}
        }
        if press == Some(Press::Delete) {
            out.value = st.fx_keys.delete_selected(of.owner, &chain, of.lanes, local).or_else(|| Some(without(&chain, of.lanes, &at_cursor, local)));
        }
    });
    let h = row.response.rect.height();
    if (h - st.fx_keys_row).abs() > 0.5 {
        st.fx_keys_row = h;
        ui.ctx().request_repaint();
    }
    if let Some(changed) = out.value {
        if let Some(c) = chain_mut(&mut st.doc.project, target) {
            *c = changed;
        }
        st.live(n_("Keyframes"));
    }
    if let Some(t) = out.cursor {
        st.set_cursor(if is_sound(target) { start + t } else { crate::timeline::snap_to_frame(start + t, rate) });
    }
    if let Some(picked) = out.copy {
        copy(st, ui.ctx(), target, &picked);
    }
    if let Some(what) = out.curves {
        crate::curves_ui::open(st, crate::curves::Which { of: target, what });
    }
    if usual || out.paste.is_some() {
        paste(st, out.paste.map_or(Place::Panel, Place::At));
    }
}

fn copy(st: &mut State, ctx: &egui::Context, target: FxTarget, picked: &[(egui::Id, Time)]) {
    let rt = st.rt.clone();
    let Some(chain) = chain_mut(&mut st.doc.project, target) else { return };
    let whole = all_keys(&rt.registry, chain).iter().all(|k| picked.contains(k));
    let settings = settings(chain, picked);
    keys_clip::copy_settings(st, ctx, target, settings, whole);
}

/// Ctrl+C: the keyframes selected in the Effects panel, if it shows some (else `false`).
pub fn copy_selected(st: &mut State, ctx: &egui::Context) -> bool {
    let Some(target) = crate::inspector::fx_target(st) else { return false };
    let picked = st.fx_keys.picked(owner(target)).to_vec();
    if !picked.is_empty() {
        copy(st, ctx, target, &picked);
    }
    !picked.is_empty()
}

/// Pastes the keyframes copied.
pub fn paste(st: &mut State, place: Place) {
    let given = keys_clip::paste(st, crate::inspector::fx_target(st), place);
    // The panel goes to the clip that got them, if it was held on another.
    if let ([(target, _)], true) = (given.as_slice(), st.fx_target.is_some()) {
        st.fx_target = Some(*target);
    }
}

/// Delete: the keyframes selected in the Effects panel, if it shows some (else `false`).
pub fn delete_selected(st: &mut State) -> bool {
    let Some(target) = crate::inspector::fx_target(st) else { return false };
    let (rt, cursor) = (st.rt.clone(), st.cursor);
    let Some((start, length)) = span(&st.doc.project, target) else { return false };
    let Some(chain) = chain_mut(&mut st.doc.project, target) else { return false };
    let local = (cursor - start).max(Time::ZERO).min(if is_clip(target) { length } else { cursor.max(length) });
    let Some(changed) = st.fx_keys.delete_selected(owner(target), chain, &|c| lanes(&rt.registry, c), local) else { return false };
    *chain = changed;
    st.live(n_("Delete keyframes"));
    true
}

/// For the captures: the setting `name` of the first effect of the clip `id` that has it, from its
/// least to its most over the clip, and back.
pub fn automate(p: &mut Project, id: rveg_engine::Id, name: &str) {
    let registry = Registry::builtin();
    let Some(e) = edit::video_event_mut(p, id) else { return };
    let length = e.length;
    for fx in &mut e.fx {
        let spec = spec(&registry, fx, name);
        let Some(rveg_core::ParamKind::Float { min, max, .. }) = spec.map(|s| s.kind.clone()) else { continue };
        let keys = [(0.05, min), (0.4, max), (0.6, (min + max) / 2.0), (0.95, min)];
        fx.params.insert(name.to_owned(), ParamValue::Float(rveg_core::Envelope::from_keys(keys.map(|(x, v)| rveg_core::Keyframe::at(length.seconds() * x, v, rveg_core::Curve::Smooth)))));
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::window::WindowKind;
    use rveg_core::{Curve, Envelope};

    #[test]
    fn a_lane_for_each_animated_setting() {
        let registry = Registry::builtin();
        let blur = registry.video_fx.iter().map(|f| f.info()).find(|i| i.params.iter().filter(|p| matches!(p.default_value(), ParamValue::Float(_))).count() >= 2).expect("an effect with two numbers");
        let numbers: Vec<&ParamSpec> = blur.params.iter().filter(|p| matches!(p.default_value(), ParamValue::Float(_))).collect();
        let s = Time::from_seconds;
        let mut chain = vec![PluginRef::with_defaults(blur), PluginRef::with_defaults(blur)];
        assert!(lanes(&registry, &mut chain).is_empty());
        // The last setting and the mix of the first, the first setting of the second (from its very
        // start), and a mask.
        let ramp = || ParamValue::Float(Envelope::ramp(s(0.0), 1.0, s(2.0), 3.0, Curve::Smooth));
        chain[0].params.insert("mix".into(), ramp());
        chain[0].params.insert(numbers[1].id.into(), ramp());
        let first = |v: &mut ParamValue| if let ParamValue::Float(e) = v { edit::animate(e, Time::ZERO) };
        first(chain[1].params.get_mut(numbers[0].id).unwrap());
        chain[1].mask.push(Window::new(WindowKind::Ellipse));
        edit::animate(&mut chain[1].mask[0].shape, s(1.0));
        let shown: Vec<(String, String, usize)> = lanes(&registry, &mut chain).iter().map(|l| (l.group.clone(), l.name.clone(), l.keys.keys().len())).collect();
        let (one, two) = (format!("{} 1", blur.name), format!("{} 2", blur.name));
        assert_eq!(shown, [(one.clone(), numbers[1].label.to_owned(), 2), (one, "Mix".to_owned(), 2), (two.clone(), numbers[0].label.to_owned(), 1), (two, "Ellipse".to_owned(), 2)]);
        // What is on or off has a lane too, with the name of its values, once it is animated.
        let stereo = registry.info("rveg.stereo").unwrap();
        let mut sound = vec![PluginRef::with_defaults(stereo)];
        assert!(lanes(&registry, &mut sound).is_empty());
        let spec = stereo.params.iter().find(|p| p.id == "swap").unwrap();
        let mut env = spec.stepped(sound[0].params.get("swap"));
        edit::animate(&mut env, s(1.0));
        sound[0].params.insert("swap".into(), spec.of_steps(env));
        {
            let mut found = lanes(&registry, &mut sound);
            assert_eq!((found.len(), found[0].steps.names.len(), found[0].steps.off, found[0].keys.keys().len()), (1, 2, true, 2));
            found[0].keys.choose(&[s(1.0)], 1);
            found[0].keys.shift(&[s(1.0)], s(0.5));
            found[0].keys.set_curve(&[s(1.5)], Curve::Smooth);
            found[0].keys.add(s(3.0));
        }
        let ParamValue::Float(env) = &sound[0].params["swap"] else { panic!("animated") };
        let keys: Vec<_> = env.keys().iter().map(|k| (k.time.seconds(), k.value, k.curve)).collect();
        assert_eq!(keys, [(0.0, 0.0, Curve::Hold), (1.5, 1.0, Curve::Hold), (3.0, 1.0, Curve::Hold)]);
        let lane = lanes(&registry, &mut sound)[0].id;
        let still = without(&sound, &|c| lanes(&registry, c), &[(lane, s(0.0)), (lane, s(1.5)), (lane, s(3.0))], s(2.0));
        assert_eq!(still[0].params["swap"], ParamValue::Toggle(true), "a plain value again");
        // Every keyframe of a lane taken away: a fixed value, its lane gone.
        let mix = lanes(&registry, &mut chain)[1].id;
        let still = without(&chain, &|c| lanes(&registry, c), &[(mix, s(0.0)), (mix, s(2.0))], s(2.0));
        assert_eq!(still[0].params["mix"], ParamValue::Float(Envelope::constant(3.0)));
        assert_eq!(lanes(&registry, &mut still.clone()).len(), 3);
    }
}
