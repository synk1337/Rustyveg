//! The windows of the plug-ins of others, opened from the Effects panel: which effect each one shows, and what
//! is done there, which goes into the project as if it had been done in the panel.
//!
//! A gesture is one step of the history. What the plug-in keeps beside its settings is known a moment after
//! it, and joins that step. A setting that is animated takes a keyframe at the cursor; while the project plays,
//! what the hand does is written ([`crate::hand`]).

use std::time::{Duration, Instant};

use eframe::egui;
use rveg_core::i18n::n_;
use rveg_core::{ParamKind, ParamSpec, ParamValue, Params, PluginRef, Time, tr};
use rveg_engine::plugins::called;
use rveg_engine::{Id, Project, edit};
use rveg_plugins::seats::{self, News};
use rveg_plugins::{Key, Moved};

use crate::app::{FxTarget, State};
use crate::color_ui::local_time;
use crate::hand::{self, Grip};
use crate::inspector::{half_frame, set_at};
use crate::keys::Cmd;

/// What moves outside of any gesture is done after that long without moving.
const DONE: Duration = Duration::from_millis(400);

#[derive(Default)]
pub struct Windows {
    open: Vec<One>,
    asked: Vec<Asked>,
    /// A plug-in that is not on this computer, its name, and the one to put in its place.
    pub swap: Option<(String, String, &'static rveg_plugins::Found)>,
}

enum Asked {
    Open(FxTarget, usize),
    Close(FxTarget, usize),
}

struct One {
    seat: u32,
    target: FxTarget,
    index: usize,
    /// The timeline that was open.
    timeline: Option<Id>,
    /// Its chain, as it was the last time.
    chain: Vec<PluginRef>,
    /// The settings that are being moved.
    held: Vec<&'static str>,
    /// When one last moved that nobody held.
    loose: Option<Instant>,
    /// Those whose moves are written while the project plays.
    written: Vec<&'static str>,
    /// Asked to close.
    closing: bool,
    /// Its effect is no longer there: what the window still says is about nothing.
    gone: bool,
}

impl One {
    /// Whether its timeline is the one that is open: all have a master bus, and the rest is only in one.
    fn is_here(&self, p: &Project) -> bool {
        self.target != FxTarget::Master || self.timeline == p.open_timeline
    }
}

/// How the window of an effect is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Is {
    Closed,
    /// Its plug-in takes its time.
    Coming,
    Open,
}

impl Drop for Windows {
    fn drop(&mut self) {
        self.open.iter().for_each(|w| seats::close(w.seat));
    }
}

impl Windows {
    fn of(&self, target: FxTarget, index: usize) -> Option<&One> {
        self.open.iter().find(|w| (w.target, w.index) == (target, index) && !w.closing)
    }

    pub fn is(&self, target: FxTarget, index: usize) -> Is {
        match self.of(target, index) {
            None => Is::Closed,
            Some(w) if seats::is_ready(w.seat) => Is::Open,
            Some(_) => Is::Coming,
        }
    }

    /// Opens the window of an effect at the end of the frame, if it has one.
    pub fn open(&mut self, target: FxTarget, index: usize) {
        self.asked.push(Asked::Open(target, index));
    }

    pub fn close(&mut self, target: FxTarget, index: usize) {
        self.asked.push(Asked::Close(target, index));
    }
}

/// The audio effects of `target`.
pub fn chain_of(p: &Project, target: FxTarget) -> Option<&Vec<PluginRef>> {
    match target {
        FxTarget::AudioEvent(id) => Some(&edit::audio_event(p, id)?.fx),
        FxTarget::AudioTrack(id) => Some(&p.audio_tracks.iter().find(|t| t.id == id)?.fx),
        FxTarget::Bus(id) => Some(&p.bus(id)?.fx),
        FxTarget::Master => Some(&p.master_fx),
        FxTarget::Event(_) | FxTarget::VideoTrack(_) | FxTarget::VideoOutput => None,
    }
}

fn effect_mut(p: &mut Project, target: FxTarget, index: usize) -> Option<&mut PluginRef> {
    match target {
        FxTarget::AudioEvent(id) => &mut edit::audio_event_mut(p, id)?.fx,
        FxTarget::AudioTrack(id) => &mut p.audio_tracks.iter_mut().find(|t| t.id == id)?.fx,
        FxTarget::Bus(id) => &mut p.bus_mut(id)?.fx,
        FxTarget::Master => &mut p.master_fx,
        FxTarget::Event(_) | FxTarget::VideoTrack(_) | FxTarget::VideoOutput => return None,
    }
    .get_mut(index)
}

/// As the mixer names it: see [`rveg_engine::AudioRenderer`].
fn owner(target: FxTarget) -> u64 {
    match target {
        FxTarget::Event(id) | FxTarget::AudioEvent(id) | FxTarget::VideoTrack(id) | FxTarget::AudioTrack(id) | FxTarget::Bus(id) => id.0,
        FxTarget::VideoOutput | FxTarget::Master => 0,
    }
}

fn title(st: &State, target: FxTarget, fx: &PluginRef) -> String {
    let p = &st.doc.project;
    let place = match target {
        FxTarget::AudioEvent(id) => edit::audio_event(p, id).map_or(String::new(), |e| crate::clip_sounds::clip_name(p, &st.rt, e)),
        FxTarget::AudioTrack(id) => p.audio_tracks.iter().enumerate().find(|(_, t)| t.id == id).map_or(String::new(), |(i, t)| tr!("Audio track {number} · {name}", number = i + 1, name = t.name)),
        FxTarget::Bus(id) => p.bus(id).map_or(String::new(), |b| tr!("Audio bus · {name}", name = b.name)),
        _ => tr!("Audio master bus").to_owned(),
    };
    format!("{} · {place}", called(fx))
}

/// Where in `now` is the effect that was at `index` in `before`.
fn place(before: &[PluginRef], index: usize, now: &[PluginRef]) -> Option<usize> {
    let was = before.get(index)?;
    let here = now.get(index).filter(|fx| fx.plugin == was.plugin);
    if here == Some(was) {
        return Some(index);
    }
    // The same one elsewhere, that was not there already: it was moved.
    let other = now.len() != before.len();
    let elsewhere = now.iter().enumerate().position(|(i, fx)| fx == was && (other || before.get(i) != Some(was)));
    elsewhere.or(here.map(|_| index)).or_else(|| {
        // Moved and changed at once: only if there can be no doubt.
        let mut same = now.iter().enumerate().filter(|(_, fx)| fx.plugin == was.plugin).map(|(i, _)| i);
        same.next().filter(|_| same.next().is_none())
    })
}

/// Gives a setting this value at the instant `t`: a keyframe if it is animated.
fn put(fx: &mut PluginRef, specs: &[ParamSpec], (id, v): (&str, Moved), t: Time, tolerance: Time) {
    let Some(spec) = specs.iter().find(|s| s.id == id) else { return };
    match (fx.params.entry(id.to_owned()).or_insert_with(|| spec.default_value()), v) {
        (ParamValue::Float(env), Moved::Number(x)) => set_at(env, t, tolerance, x),
        (value, Moved::Choice(_) | Moved::On(_)) if spec.steps().is_some() => {
            let k = match v {
                Moved::Choice(x) => x,
                v => (v == Moved::On(true)).into(),
            };
            let mut env = spec.stepped(Some(value));
            set_at(&mut env, t, tolerance, k as f32);
            *value = spec.of_steps(env);
        }
        _ => {}
    }
}

/// What a hand does in the window number `k` to a setting that is animated, while the project plays; `v`: its new
/// value, `None` if it did not move. `false`: it is not such a setting.
fn write(st: &mut State, ctx: &egui::Context, k: usize, id: &'static str, v: Option<f32>, held: bool) -> bool {
    let (w, near) = (&st.windows.open[k], half_frame(st.doc.project.settings.frame_rate));
    let (target, index, seat, t) = (w.target, w.index, w.seat, local_time(st, w.target));
    let spec = w.chain.get(index).and_then(|fx| rveg_plugins::found(&fx.plugin)).and_then(|f| f.info.params.iter().find(|s| s.id == id));
    let Some(ParamKind::Float { min, max, .. }) = spec.map(|s| &s.kind) else { return false };
    let Some(ParamValue::Float(env)) = effect_mut(&mut st.doc.project, target, index).and_then(|fx| fx.params.get_mut(id)) else { return false };
    if v.is_some() && !(st.playing && env.is_animated()) {
        return false;
    }
    if hand::set(ctx, env, v, Grip { id: egui::Id::unique((seat, id)), t, near, held, at: &hand::along(*min, *max) }) {
        st.doc.touch();
    }
    let written = &mut st.windows.open[k].written;
    written.retain(|w| *w != id);
    if held {
        written.push(id);
    }
    true
}

/// What was being done elsewhere is a step of its own.
fn settle(st: &mut State) {
    let label = st.live_label.take().unwrap_or(n_("Change"));
    st.doc.checkpoint(label);
}

/// The name of the steps of the history that are made there.
const STEP: &str = n_("Effects");

/// Puts what was done in the windows into the project. Returns the commands whose keys were pressed there.
pub fn take(st: &mut State, ctx: &egui::Context) -> Vec<Cmd> {
    let keys = receive(st, ctx, seats::news());
    for k in 0..st.windows.open.len() {
        let w = &mut st.windows.open[k];
        let over = w.loose.is_some_and(|t| t.elapsed() >= DONE);
        if over {
            w.loose = None;
        }
        // A knob that is held still is held all the same.
        let (free, here) = (w.loose.is_some(), !w.gone);
        for id in w.written.clone() {
            let held = free || st.windows.open[k].held.contains(&id);
            if !(here && write(st, ctx, k, id, None, held)) {
                st.windows.open[k].written.retain(|w| *w != id);
            }
        }
        if over {
            st.doc.checkpoint(STEP);
        } else if let Some(t) = st.windows.open[k].loose {
            ctx.request_repaint_after(DONE.saturating_sub(t.elapsed()));
        }
    }
    keys
}

fn receive(st: &mut State, ctx: &egui::Context, all: Vec<(u32, News)>) -> Vec<Cmd> {
    let mut keys = Vec::new();
    for (seat, news) in all {
        let Some(k) = st.windows.open.iter().position(|w| w.seat == seat) else { continue };
        let w = &mut st.windows.open[k];
        let (target, index) = (w.target, w.index);
        let there = !w.gone && w.is_here(&st.doc.project);
        let specs = w.chain.get(index).and_then(|fx| rveg_plugins::found(&fx.plugin)).map_or(&[][..], |f| f.info.params);
        let name = w.chain.get(index).map(|fx| called(fx).to_owned()).unwrap_or_default();
        let (alone, calm) = (w.held.is_empty() && w.loose.is_none(), w.held.is_empty());
        let (t, tolerance) = (local_time(st, target), half_frame(st.doc.project.settings.frame_rate));
        let w = &mut st.windows.open[k];
        match news {
            News::Closed(why) => {
                crate::robot::note(&format!("the window of {name} closes: {why:?}"));
                for id in if there { w.written.clone() } else { Vec::new() } {
                    write(st, ctx, k, id, None, false);
                }
                let w = st.windows.open.remove(k);
                if !(w.held.is_empty() && w.loose.is_none()) {
                    st.doc.checkpoint(STEP);
                }
                if let Some(why) = why.filter(|w| !w.is_empty()) {
                    st.status = tr!("{name}: {error}", name = name, error = why);
                }
            }
            News::Key(key) => keys.push(match key {
                Key::Space => crate::keys::play(),
                Key::Undo => Cmd::Undo,
                Key::Redo => Cmd::Redo,
                Key::Save => Cmd::Save,
            }),
            News::TooMuch => st.status = tr!("“{name}” keeps too much for a project: only its settings are saved", name = name),
            _ if !there => {}
            News::Begin(id) => {
                w.held.push(id);
                if calm {
                    w.loose = None;
                    settle(st);
                }
            }
            News::Value(id, v) => {
                if calm {
                    w.loose = Some(Instant::now());
                }
                if alone {
                    settle(st);
                }
                let written = matches!(v, Moved::Number(x) if write(st, ctx, k, id, Some(x), true));
                if let Some(fx) = effect_mut(&mut st.doc.project, target, index).filter(|_| !written) {
                    put(fx, specs, (id, v), t, tolerance);
                    st.doc.touch();
                }
            }
            News::End(id) => {
                w.held.retain(|h| *h != id);
                let over = w.held.is_empty();
                if w.written.contains(&id) {
                    write(st, ctx, k, id, None, false);
                }
                if over {
                    st.doc.checkpoint(STEP);
                }
            }
            News::Kept { state, values, acted } => {
                let change = |p: &mut Project| {
                    let Some(fx) = effect_mut(p, target, index) else { return };
                    if state.is_some() {
                        fx.state.clone_from(&state);
                    }
                    values.iter().for_each(|v| put(fx, specs, *v, t, tolerance));
                };
                if acted && calm {
                    w.loose = None;
                    if alone {
                        settle(st);
                    }
                    change(&mut st.doc.project);
                    st.doc.touch();
                    st.doc.checkpoint(STEP);
                } else {
                    // It comes with what is already a step.
                    st.doc.note(change);
                }
            }
        }
        // What it did itself is not a move of its effect.
        if let Some(w) = st.windows.open.get_mut(k).filter(|w| w.seat == seat)
            && there
            && let Some(chain) = chain_of(&st.doc.project, target)
        {
            w.chain.clone_from(chain);
        }
    }
    keys
}

/// Opens and closes what was asked for, and shows in the windows what the project has at the cursor.
pub fn follow(st: &mut State, main: crate::windows::Handle) {
    for asked in std::mem::take(&mut st.windows.asked) {
        match asked {
            Asked::Close(target, index) => {
                if let Some(w) = st.windows.open.iter_mut().find(|w| (w.target, w.index) == (target, index) && !w.closing) {
                    w.closing = true;
                    seats::close(w.seat);
                }
            }
            Asked::Open(target, index) => {
                let Some(chain) = chain_of(&st.doc.project, target) else { continue };
                let Some((fx, found)) = chain.get(index).and_then(|fx| Some((fx, rveg_plugins::found(&fx.plugin)?))) else { continue };
                if st.windows.of(target, index).is_some() || !seats::has_window(&fx.plugin) {
                    continue;
                }
                // One that failed is tried again: someone wants to see it.
                if rveg_plugins::trouble(&fx.plugin).is_some() {
                    rveg_plugins::forgive(&fx.plugin);
                }
                let params = Params::new(found.info.params, &fx.params).with(fx.state.as_ref());
                if let Some(seat) = seats::open(owner(target), index, &fx.plugin, &params, local_time(st, target), &title(st, target, fx), main.raw()) {
                    crate::robot::note(&format!("the window of {} opens", fx.name));
                    let (timeline, chain) = (st.doc.project.open_timeline, chain.clone());
                    st.windows.open.push(One { seat, target, index, timeline, chain, held: Vec::new(), loose: None, written: Vec::new(), closing: false, gone: false });
                }
            }
        }
    }
    let mut all = std::mem::take(&mut st.windows.open);
    for w in all.iter_mut().filter(|w| !w.gone) {
        let chain = chain_of(&st.doc.project, w.target).filter(|_| w.is_here(&st.doc.project));
        let Some((index, chain)) = chain.and_then(|c| Some((place(&w.chain, w.index, c)?, c))) else {
            (w.gone, w.closing) = (true, true);
            seats::close(w.seat);
            continue;
        };
        if index != w.index {
            w.index = index;
            seats::moved(w.seat, owner(w.target), index);
        }
        if *chain != w.chain {
            w.chain.clone_from(chain);
        }
        let fx = &chain[index];
        if let Some(found) = rveg_plugins::found(&fx.plugin) {
            seats::follow(w.seat, &Params::new(found.info.params, &fx.params).with(fx.state.as_ref()), local_time(st, w.target));
        }
    }
    st.windows.open = all;
}

#[cfg(test)]
mod tests {
    use rveg_core::{Chunk, Curve, Envelope, ParamValues};
    use rveg_engine::Document;

    use super::*;

    use crate::plugins_ui::made_up::{self, WARM};

    /// A project whose master has two effects, the window of the second one being open.
    fn state() -> State {
        made_up::are_here();
        let mut st = State::open(Document::new(Project::default()), None);
        let warm = rveg_engine::plugins::fresh(&rveg_plugins::found(WARM).unwrap().info);
        st.doc.edit("start", |p| p.master_fx = vec![PluginRef::new("rveg.reverb", Default::default()), warm]);
        let chain = st.doc.project.master_fx.clone();
        st.windows.open.push(One { seat: 7, target: FxTarget::Master, index: 1, timeline: None, chain, held: Vec::new(), loose: None, written: Vec::new(), closing: false, gone: false });
        st
    }

    fn warm(st: &State) -> &PluginRef {
        st.doc.project.master_fx.iter().find(|f| f.plugin == WARM).unwrap()
    }

    fn told(st: &mut State, news: impl IntoIterator<Item = News>) {
        receive(st, &egui::Context::default(), news.into_iter().map(|n| (7, n)).collect());
    }

    fn kept(n: u8, acted: bool) -> News {
        News::Kept { state: Some(Chunk::new(vec![n])), values: Vec::new(), acted }
    }

    #[test]
    fn a_gesture_is_one_step_with_what_the_plug_in_keeps() {
        let mut st = state();
        // A slider of the panel is still moving: it is a step of its own.
        st.doc.project.master_volume_db = Envelope::constant(-3.0);
        st.live("Master volume");
        let steps = st.doc.history.len();
        told(&mut st, [News::Begin("1"), News::Value("1", Moved::Number(0.6)), News::Value("1", Moved::Number(0.7))]);
        assert_eq!((st.doc.history.len(), st.doc.history.undo_label()), (steps + 1, Some("Master volume")));
        told(&mut st, [News::Value("1", Moved::Number(0.8)), News::End("1")]);
        assert_eq!(st.doc.history.len(), steps + 2);
        told(&mut st, [kept(1, false)]);
        assert_eq!(st.doc.history.len(), steps + 2, "it joins the gesture");
        let after = warm(&st).clone();
        assert_eq!((&after.params, &after.state), (&ParamValues::from([("1".to_owned(), 0.8.into())]), &Some(Chunk::new(vec![1]))));
        st.doc.undo();
        assert!(warm(&st).params.is_empty() && warm(&st).state.is_none());
        st.doc.redo();
        assert_eq!(*warm(&st), after);
        // Something that is not among its settings: a step. What it says by itself: none.
        told(&mut st, [kept(2, true)]);
        assert_eq!(st.doc.history.len(), steps + 3);
        told(&mut st, [kept(3, false)]);
        assert_eq!(st.doc.history.len(), steps + 3);
        assert_eq!(warm(&st).state, Some(Chunk::new(vec![3])));
        st.doc.undo();
        assert_eq!(*warm(&st), after);
    }

    #[test]
    fn a_setting_that_nobody_holds_is_a_step_once_it_is_still() {
        let mut st = state();
        let (steps, ctx) = (st.doc.history.len(), egui::Context::default());
        told(&mut st, [News::Value("1", Moved::Number(0.1)), News::Value("2", Moved::Number(0.2))]);
        take(&mut st, &ctx);
        assert_eq!(st.doc.history.len(), steps);
        std::thread::sleep(DONE);
        take(&mut st, &ctx);
        assert_eq!(st.doc.history.len(), steps + 1);
        st.doc.undo();
        assert!(warm(&st).params.is_empty());
    }

    #[test]
    fn an_animated_setting_takes_a_keyframe_at_the_cursor() {
        let mut st = state();
        let mut heat = Envelope::constant(0.0);
        heat.insert(rveg_core::Keyframe::new(Time::from_seconds(4.0), 1.0, Default::default()));
        st.doc.edit("animated", |p| drop(p.master_fx[1].params.insert("1".into(), ParamValue::Float(heat))));
        st.cursor = Time::from_seconds(2.0);
        told(&mut st, [News::Begin("1"), News::Value("1", Moved::Number(0.9)), News::Value("1", Moved::Number(0.2)), News::End("1")]);
        let Some(ParamValue::Float(heat)) = warm(&st).params.get("1") else { panic!() };
        assert_eq!(heat.keys().iter().map(|k| (k.time.seconds(), k.value)).collect::<Vec<_>>(), [(0.0, 0.0), (2.0, 0.2), (4.0, 1.0)]);
    }

    #[test]
    fn a_switch_that_is_animated_takes_one_too() {
        let mut st = state();
        told(&mut st, [News::Value("3", Moved::On(true))]);
        assert_eq!(warm(&st).params["3"], ParamValue::Toggle(true), "it is not animated");
        let spec = &rveg_plugins::found(WARM).unwrap().info.params[2];
        let mut fan = spec.stepped(Some(&ParamValue::Toggle(false)));
        edit::animate(&mut fan, Time::ZERO);
        st.doc.edit("animated", |p| drop(p.master_fx[1].params.insert("3".into(), spec.of_steps(fan))));
        for (t, on) in [(1.0, true), (2.0, false)] {
            st.cursor = Time::from_seconds(t);
            told(&mut st, [News::Value("3", Moved::On(on))]);
        }
        let ParamValue::Float(fan) = &warm(&st).params["3"] else { panic!() };
        assert_eq!(fan.keys().iter().map(|k| (k.time.seconds(), k.value, k.curve)).collect::<Vec<_>>(), [(0.0, 0.0, Curve::Hold), (1.0, 1.0, Curve::Hold), (2.0, 0.0, Curve::Hold)]);
    }

    #[test]
    fn what_a_hand_does_while_the_project_plays_is_written_in_one_step() {
        let (mut st, ctx) = (state(), egui::Context::default());
        let heat = Envelope::from_keys([(0.0, 0.0), (10.0, 0.0)].map(|(t, v)| rveg_core::Keyframe::at(t, v, Curve::Linear)));
        st.doc.edit("animated", |p| drop(p.master_fx[1].params.insert("1".into(), ParamValue::Float(heat))));
        let (before, steps) = (st.doc.project.clone(), st.doc.history.len());
        st.playing = true;
        hand::playing(&ctx, true);
        let play = |st: &mut State, from: f64, to: f64, news: &dyn Fn(f64) -> Option<News>| {
            for i in 0..=((to - from) * 60.0) as usize {
                let t = from + i as f64 / 60.0;
                st.cursor = Time::from_seconds(t);
                receive(st, &ctx, news(t).into_iter().map(|n| (7, n)).collect());
                take(st, &ctx);
            }
        };
        told(&mut st, [News::Begin("1")]);
        // It turns for a second, stays held without a word for another, and is let go.
        play(&mut st, 1.0, 2.0, &|t| Some(News::Value("1", Moved::Number((t - 1.0) as f32))));
        play(&mut st, 2.0, 3.0, &|_| None);
        assert_eq!(st.doc.history.len(), steps, "still going");
        receive(&mut st, &ctx, vec![(7, News::End("1"))]);
        take(&mut st, &ctx);
        play(&mut st, 3.0, 4.0, &|_| None);
        assert_eq!(st.doc.history.len(), steps + 1);
        let ParamValue::Float(heat) = &warm(&st).params["1"] else { panic!() };
        let at = |t: f64| (heat.value_at(Time::from_seconds(t)) * 100.0).round();
        assert_eq!([0.5, 1.5, 1.9, 2.5, 2.98, 3.5].map(at), [0.0, 50.0, 90.0, 100.0, 100.0, 0.0]);
        assert!(heat.keys().len() <= 7, "{:?}", heat.keys());
        st.doc.undo();
        assert_eq!(st.doc.project, before);
    }

    #[test]
    fn a_window_follows_its_effect() {
        let mut st = state();
        let main = crate::windows::Handle::default();
        st.doc.edit("moved", |p| p.master_fx.swap(0, 1));
        follow(&mut st, main);
        assert_eq!((st.windows.open[0].index, st.windows.open[0].gone), (0, false));
        told(&mut st, [News::Begin("2"), News::Value("2", Moved::Number(0.3)), News::End("2")]);
        assert_eq!(st.doc.project.master_fx[0].params.len(), 1);
        // Gone: what it still says is about nothing.
        st.doc.edit("removed", |p| drop(p.master_fx.remove(0)));
        follow(&mut st, main);
        assert!(st.windows.open[0].gone && st.windows.is(FxTarget::Master, 0) == Is::Closed);
        let before = st.doc.project.clone();
        told(&mut st, [News::Value("1", Moved::Number(0.1)), kept(4, true)]);
        assert_eq!(st.doc.project, before);
        told(&mut st, [News::Closed(None)]);
        assert!(st.windows.open.is_empty());
    }

    #[test]
    fn the_place_of_an_effect_is_found_again() {
        let fx = |id: &str, v: f32| PluginRef::new(id, ParamValues::from([("v".to_owned(), v.into())]));
        let (a, b, c) = (fx("x", 1.0), fx("x", 2.0), fx("y", 1.0));
        let of = |all: &[&PluginRef]| all.iter().map(|f| (*f).clone()).collect::<Vec<_>>();
        let was = of(&[&a, &b, &c]);
        assert_eq!(place(&was, 0, &was), Some(0));
        // Swapped, one before it gone, one before it added.
        assert_eq!(place(&was, 0, &of(&[&b, &a, &c])), Some(1));
        assert_eq!(place(&was, 1, &of(&[&b, &c])), Some(0));
        assert_eq!(place(&was, 2, &of(&[&fx("z", 0.0), &a, &b, &c])), Some(3));
        // Changed where it is, even into, or away from, what another one is.
        assert_eq!(place(&was, 0, &of(&[&b, &b, &c])), Some(0));
        assert_eq!(place(&of(&[&a, &a]), 0, &of(&[&b, &a])), Some(0));
        // Moved and changed at once: the only one of its kind.
        assert_eq!(place(&was, 2, &of(&[&fx("y", 5.0), &a, &b])), Some(0));
        assert_eq!(place(&was, 2, &of(&[&a, &b])), None);
        assert_eq!(place(&was, 0, &[]), None);
    }
}
