//! Keyframes copied from a clip to others: those of its Pan/Crop, or of the settings of its effects
//! (Ctrl+C and Ctrl+V in the panels, their buttons and their menus).
//!
//! All the keyframes of a clip, given to another one, go as far from its start as they were from
//! that of theirs. Some of them only, or on the clip they come from: the first one at the cursor.

use eframe::egui;
use rveg_core::i18n::n_;
use rveg_core::{Envelope, Keyframe, ParamValue, PluginRef, Time, tr, trn};
use rveg_engine::own_moves::Copied;
use rveg_engine::{Id, Registry, edit};

use crate::app::{FxTarget, State};
use crate::fx_keys;
use crate::timeline::snap_to_frame;

/// The keyframes of a setting of an effect.
#[derive(Clone, Debug)]
pub struct Setting {
    /// The effect as it was, and which of its kind it is in its chain.
    pub fx: PluginRef,
    pub nth: usize,
    pub name: String,
    pub keys: Vec<Keyframe<f32>>,
}

enum What {
    Frames(Box<Copied>),
    Settings(Vec<Setting>),
}

struct Kept {
    what: What,
    from: FxTarget,
    /// All those of the clip.
    whole: bool,
    /// They come from another project: `from` names nothing in this one.
    away: bool,
}

#[derive(Default)]
pub struct KeysClip {
    kept: Option<Kept>,
    /// They are the last thing copied: Ctrl+V pastes them.
    pub paste: bool,
}

impl KeysClip {
    /// The same, in another project.
    pub fn elsewhere(mut self) -> KeysClip {
        if let Some(kept) = &mut self.kept {
            kept.away = true;
        }
        self
    }

    /// Whether keyframes of a Pan/Crop (`frames`), or of effects, can be pasted.
    pub fn holds(&self, frames: bool) -> bool {
        self.kept.as_ref().is_some_and(|k| matches!(k.what, What::Frames(_)) == frames)
    }
}

/// Where keyframes go.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Place {
    /// As the header of this file says, on the selected clips.
    Usual,
    /// The same, from a button of the panel: on the clip it shows, if it is not one of those.
    Panel,
    /// The first one at this instant of the clip.
    At(Time),
}

fn keep(st: &mut State, ctx: &egui::Context, n: usize, kept: Kept) {
    st.keys_clip = KeysClip { kept: Some(kept), paste: true };
    st.transitions.paste = false;
    crate::app::claim_clipboard(ctx);
    st.status = trn!("{n} keyframe copied: select another clip, or move the cursor, and press Ctrl+V", "{n} keyframes copied: select another clip, or move the cursor, and press Ctrl+V", n);
}

/// Copies the keyframes at `times` of the Pan/Crop of the clip `id`.
pub fn copy_frames(st: &mut State, ctx: &egui::Context, id: Id, times: &[Time]) {
    let all = edit::video_event(&st.doc.project, id).and_then(|e| e.pan_crop.as_ref()).map_or(0, |pc| pc.frame.keys().len());
    if let Some(copied) = Copied::of(&st.doc.project, &st.rt, id).and_then(|c| c.keys(times)) {
        keep(st, ctx, times.len(), Kept { what: What::Frames(Box::new(copied)), from: FxTarget::Event(id), whole: times.len() == all, away: false });
    }
}

/// Copies keyframes of the effects of `from`; `whole`: all those it has.
pub fn copy_settings(st: &mut State, ctx: &egui::Context, from: FxTarget, settings: Vec<Setting>, whole: bool) {
    let n = settings.iter().map(|s| s.keys.len()).sum();
    if n == 0 {
        st.status = tr!("The keyframes of a mask stay with it: copy those of the settings").into();
        return;
    }
    keep(st, ctx, n, Kept { what: What::Settings(settings), from, whole, away: false });
}

/// Where the clip the keyframes of `target` belong to starts, and how long it is; `None`: a track,
/// an output, whose time is the project's.
fn clip(st: &State, target: FxTarget) -> Option<(Time, Time)> {
    match target {
        FxTarget::Event(id) => edit::video_event(&st.doc.project, id).map(|e| (e.start, e.length)),
        FxTarget::AudioEvent(id) => edit::audio_event(&st.doc.project, id).map(|e| (e.start, e.length)),
        _ => None,
    }
}

/// The instant of the first keyframe on `target`, among `n` that get some; `None`: the same as where
/// they come from.
fn instant(st: &State, kept: &Kept, target: FxTarget, n: usize, place: Place) -> Option<Time> {
    if let Place::At(t) = place {
        return Some(t);
    }
    if kept.whole && (kept.away || target != kept.from) || n > 1 {
        return None;
    }
    let sound = matches!(target, FxTarget::AudioEvent(_) | FxTarget::AudioTrack(_) | FxTarget::Master);
    let cursor = if sound { st.cursor } else { snap_to_frame(st.cursor, st.doc.project.settings.frame_rate) };
    match clip(st, target) {
        // Away from the clip, the cursor says nothing.
        Some((start, length)) => (start..=start + length).contains(&cursor).then(|| cursor - start),
        None => Some(cursor),
    }
}

/// Pastes the keyframes copied, on the selected clips or on what the panel shows (`shown`).
/// Returns the clips that got some, and the instants of the keyframes there.
pub fn paste(st: &mut State, shown: Option<FxTarget>, place: Place) -> Vec<(FxTarget, Vec<Time>)> {
    let Some(kept) = st.keys_clip.kept.take() else { return Vec::new() };
    let given = give(st, &kept, shown, place);
    st.keys_clip.kept = Some(kept);
    given
}

fn give(st: &mut State, kept: &Kept, shown: Option<FxTarget>, place: Place) -> Vec<(FxTarget, Vec<Time>)> {
    let p = &st.doc.project;
    let sound = matches!(kept.from, FxTarget::AudioEvent(_) | FxTarget::AudioTrack(_) | FxTarget::Master);
    let fits = |t: &FxTarget| sound == matches!(t, FxTarget::AudioEvent(_) | FxTarget::AudioTrack(_) | FxTarget::Master);
    let selected = st.selection.iter().filter_map(|id| match sound {
        true => edit::audio_event(p, *id).map(|_| FxTarget::AudioEvent(*id)),
        false => edit::video_event(p, *id).map(|_| FxTarget::Event(*id)),
    });
    let shown = shown.filter(fits);
    let mut targets: Vec<FxTarget> = selected.collect();
    let alone = |t: &FxTarget| match (t, place) {
        (FxTarget::Event(_) | FxTarget::AudioEvent(_), Place::Usual) => targets.is_empty(),
        (FxTarget::Event(_) | FxTarget::AudioEvent(_), Place::Panel) => !targets.contains(t),
        // A track, an output; where the menu was opened.
        _ => true,
    };
    if let Some(t) = shown.filter(alone) {
        targets = vec![t];
    }
    if targets.is_empty() {
        st.status = tr!("Select the clip these keyframes go to").into();
        return Vec::new();
    }
    let instants: Vec<Option<Time>> = targets.iter().map(|t| instant(st, kept, *t, targets.len(), place)).collect();
    let rt = st.rt.clone();
    let mut given = Vec::new();
    st.doc.edit(n_("Paste keyframes"), |p| {
        for (target, at) in targets.iter().zip(&instants) {
            let times = match (&kept.what, target) {
                (What::Frames(copied), FxTarget::Event(id)) => copied.paste_keys(p, &rt, *id, *at),
                (What::Frames(_), _) => Vec::new(),
                (What::Settings(settings), _) => fx_keys::chain_mut(p, *target).map_or(Vec::new(), |chain| paste_settings(&rt.registry, chain, settings, *at)),
            };
            if !times.is_empty() {
                given.push((*target, times));
            }
        }
    });
    let n = given.first().map_or(0, |g| g.1.len());
    st.status = match (given.len(), instants[0]) {
        (0, _) => return given,
        (1, Some(_)) if !matches!(place, Place::At(_)) => trn!("{n} keyframe pasted at the cursor", "{n} keyframes pasted from the cursor on", n),
        (1, Some(_)) => trn!("{n} keyframe pasted", "{n} keyframes pasted", n),
        (1, None) => trn!("{n} keyframe pasted, at the same time from the start of the clip", "{n} keyframes pasted, at the same times from the start of the clip", n),
        (clips, _) => trn!("Keyframes pasted on {n} clip, at the same times from its start", "Keyframes pasted on {n} clips, at the same times from their start", clips),
    };
    given
}

/// Gives keyframes to the settings of `chain`: those of the same effect, which is added if it is not
/// there. The first one goes to `at` (`None`: they keep their instants); those they cover give way.
/// Returns their instants, setting by setting.
fn paste_settings(registry: &Registry, chain: &mut Vec<PluginRef>, settings: &[Setting], at: Option<Time>) -> Vec<Time> {
    let Some(first) = settings.iter().flat_map(|s| &s.keys).map(|k| k.time).min() else { return Vec::new() };
    let by = at.map_or(Time::ZERO, |t| t - first);
    let mut times = Vec::new();
    for s in settings.iter().filter(|s| !s.keys.is_empty() && registry.info(&s.fx.plugin).is_some()) {
        let place = |chain: &[PluginRef]| chain.iter().enumerate().filter(|(_, f)| f.plugin == s.fx.plugin).nth(s.nth).map(|(i, _)| i);
        while place(chain).is_none() {
            // As it is at its first keyframe copied, without the animations left behind.
            let mut fx = PluginRef { mask: Vec::new(), ..s.fx.clone() };
            for v in fx.params.values_mut() {
                if let ParamValue::Float(env) = v {
                    *env = Envelope::constant(env.value_at(first));
                }
            }
            chain.push(fx);
        }
        let Some(fx) = place(chain).map(|i| &mut chain[i]) else { continue };
        let pasted: Vec<_> = s.keys.iter().map(|k| Keyframe { time: k.time + by, ..k.clone() }).collect();
        let covered = pasted[0].time..=pasted[pasted.len() - 1].time;
        let own = match fx.params.get(&s.name) {
            Some(ParamValue::Float(env)) if env.is_animated() => env.keys().iter().filter(|k| !covered.contains(&k.time)).cloned().collect(),
            _ => Vec::new(),
        };
        times.extend(pasted.iter().map(|k| k.time));
        fx.params.insert(s.name.clone(), ParamValue::Float(Envelope::from_keys(own.into_iter().chain(pasted)).animated()));
    }
    times
}

#[cfg(test)]
mod tests {
    use rveg_core::Curve;
    use rveg_engine::Document;

    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn state() -> (State, Vec<Id>) {
        let mut st = State::open(Document::new(rveg_engine::demo::build()), None);
        let ids: Vec<Id> = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).take(3).collect();
        for id in &ids {
            edit::video_event_mut(&mut st.doc.project, *id).unwrap().pan_crop = None;
        }
        (st, ids)
    }

    /// Zooms on the clip `id` at `times` (s).
    fn animate(st: &mut State, id: Id, times: &[f64]) {
        let base = rveg_engine::moves::default_frame(&st.doc.project, &st.rt, id).unwrap();
        let r = base.frame.keys()[0].value;
        let keys = times.iter().enumerate().map(|(i, t)| Keyframe::at(*t, r.zoom(1.0 + i as f64 / 4.0), Curve::Smooth));
        let pc = rveg_video::PanCrop { frame: Envelope::from_keys(keys), still: false, ..base };
        edit::video_event_mut(&mut st.doc.project, id).unwrap().pan_crop = Some(pc);
    }

    fn times(st: &State, id: Id) -> Vec<f64> {
        let pc = edit::video_event(&st.doc.project, id).unwrap().pan_crop.clone();
        pc.map_or(Vec::new(), |pc| pc.frame.keys().iter().map(|k| (k.time.seconds() * 100.0).round() / 100.0).collect())
    }

    #[test]
    fn all_the_keyframes_of_a_clip_go_to_others_at_the_same_times() {
        let (mut st, ids) = state();
        let ctx = egui::Context::default();
        animate(&mut st, ids[0], &[0.1, 0.5, 0.9]);
        copy_frames(&mut st, &ctx, ids[0], &[s(0.1), s(0.5), s(0.9)]);
        assert!(st.keys_clip.paste && st.keys_clip.holds(true) && !st.keys_clip.holds(false));
        st.selection = ids[1..].to_vec();
        assert_eq!(paste(&mut st, None, Place::Usual).len(), 2);
        assert_eq!((times(&st, ids[1]), times(&st, ids[2])), (vec![0.1, 0.5, 0.9], vec![0.1, 0.5, 0.9]));
        // The button of a panel that shows another clip: on that one.
        st.doc.undo();
        assert_eq!(times(&st, ids[1]).len(), 0);
        st.selection = vec![ids[2]];
        paste(&mut st, Some(FxTarget::Event(ids[1])), Place::Panel);
        assert_eq!((times(&st, ids[1]).len(), times(&st, ids[2]).len()), (3, 0));
    }

    #[test]
    fn some_of_them_start_at_the_cursor() {
        let (mut st, ids) = state();
        let ctx = egui::Context::default();
        animate(&mut st, ids[0], &[0.0, 0.2, 0.4]);
        copy_frames(&mut st, &ctx, ids[0], &[s(0.2), s(0.4)]);
        // On the same clip, further on.
        let rate = st.doc.project.settings.frame_rate;
        let start = edit::video_event(&st.doc.project, ids[0]).unwrap().start;
        st.selection = vec![ids[0]];
        st.set_cursor(snap_to_frame(start + s(1.0), rate));
        assert_eq!(paste(&mut st, None, Place::Usual)[0].1.len(), 2);
        let at = (st.cursor - start).seconds();
        let there = times(&st, ids[0]);
        assert!(there.len() == 5 && (there[3] - at).abs() < 0.01 && (there[4] - at - 0.2).abs() < 0.01, "{there:?}");
        // Where the menu was opened, whatever is selected.
        st.selection = vec![ids[1]];
        paste(&mut st, Some(FxTarget::Event(ids[0])), Place::At(s(1.5)));
        assert_eq!((times(&st, ids[0]).len(), times(&st, ids[1]).len()), (7, 0));
    }

    #[test]
    fn the_settings_of_an_effect_find_theirs_or_bring_it() {
        let registry = Registry::builtin();
        let blur = registry.video_fx.iter().map(|f| f.info()).find(|i| i.params.iter().any(|p| matches!(p.default_value(), ParamValue::Float(_)))).unwrap();
        let name = blur.params.iter().find(|p| matches!(p.default_value(), ParamValue::Float(_))).unwrap().id.to_owned();
        let env = Envelope::ramp(s(1.0), 1.0, s(2.0), 3.0, Curve::Smooth);
        let mut fx = PluginRef::with_defaults(blur);
        fx.params.insert(name.clone(), ParamValue::Float(env.clone()));
        let setting = Setting { fx, nth: 0, name: name.clone(), keys: env.keys().to_vec() };
        let keys = |chain: &[PluginRef]| match &chain[0].params[&name] {
            ParamValue::Float(e) => e.keys().iter().map(|k| k.time.seconds()).collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        let mut chain = Vec::new();
        assert_eq!(paste_settings(&registry, &mut chain, std::slice::from_ref(&setting), None), [s(1.0), s(2.0)]);
        assert_eq!((chain.len(), keys(&chain)), (1, vec![1.0, 2.0]));
        // Again, further on: the same effect, and the keyframes it covers go.
        paste_settings(&registry, &mut chain, &[setting], Some(s(1.5)));
        assert_eq!((chain.len(), keys(&chain)), (1, vec![1.0, 1.5, 2.5]));
    }
}
