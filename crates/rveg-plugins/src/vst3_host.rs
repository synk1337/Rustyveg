//! A host of VST 3 plug-ins ([`crate::vst3`]).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rveg_audio::fx::Pulse;

use crate::clap::text_in;
use crate::com::{Com, Held};
use crate::fx::STEP;
use crate::hands::Hands;
use crate::serve::{self, Player, State, without_tiny_numbers};
use crate::toy::Toy;
use crate::vst3::*;
use crate::vst3_objects::{Around, Asked, Host, Moves, Told, around, changes, handler, host, kept, last_moves, no_notes, set_moves, stream};
use crate::window::{Face, NO_WINDOW};
use crate::wire::{Block, Card, Change, Setting, Sound};
use crate::wiring::{MOST, Side, give, take};

pub struct Library {
    factory: Com<Factory>,
    /// The same by its second and its third versions, when it has them. Each of them has its own address, and
    /// what they added is only there.
    second: Option<Com<Factory>>,
    third: Option<Com<Factory>>,
    host: Host,
}

/// The functions of an object of a plug-in, each called with it.
macro_rules! call {
    ($object:expr, $($f:ident).+ $(, $a:expr)*) => {
        ($object.f().$($f).+)($object.at() $(, $a)*)
    };
}

impl Library {
    pub fn open(path: &Path, toy: Option<Toy>) -> Result<Library, String> {
        let factory = match toy {
            Some(toy) => toy.vst3_factory(),
            None => {
                #[cfg(windows)]
                // SAFETY: the functions that every library of this kind has, of these shapes since its first
                // version.
                let found = unsafe {
                    let library = rveg_core::program::Library::of_others(path).map_err(|e| e.to_string())?;
                    if let Some(init) = library.function(c"InitDll") {
                        let init: unsafe extern "system" fn() -> u8 = std::mem::transmute(init);
                        if init() == 0 {
                            return Err("its library did not start".into());
                        }
                    }
                    let get = library.function(c"GetPluginFactory").ok_or("it has no plug-in in it")?;
                    let get: unsafe extern "system" fn() -> *mut c_void = std::mem::transmute(get);
                    get()
                };
                #[cfg(not(windows))]
                let found = {
                    let _ = path;
                    return Err("not on this system yet".into());
                };
                found
            }
        };
        // SAFETY: what it gives is held once, for whoever asked.
        let factory = unsafe { Com::<Factory>::own(factory) }.ok_or("it has no plug-in in it")?;
        let (second, third) = (factory.query::<Factory>(&FACTORY_2), factory.query::<Factory>(&FACTORY_3));
        let host = host();
        if let Some(third) = &third {
            // SAFETY: its third version, which has this function.
            unsafe { call!(third, set_host, host.at()) };
        }
        Ok(Library { factory, second, third, host })
    }

    /// Its plug-ins, each with its class.
    fn cards(&self) -> Vec<(Tuid, Card)> {
        // SAFETY: on the first thread, with room for what is written, where zeros are a value; the functions
        // of its second and third versions only when it has them.
        let card = |i: i32| unsafe {
            let mut c: Box<ClassW> = Box::new(std::mem::zeroed());
            if self.third.as_ref().is_some_and(|f| call!(f, class_unicode, i, &mut *c) == OK) {
                return Some((c.id, text_in(&c.category), wide_in(&c.name), text_in(&c.kinds), wide_in(&c.vendor), wide_in(&c.version)));
            }
            let mut c: Box<Class2> = Box::new(std::mem::zeroed());
            if self.second.as_ref().is_some_and(|f| call!(f, class_2, i, &mut *c) == OK) {
                return Some((c.id, text_in(&c.category), text_in(&c.name), text_in(&c.kinds), text_in(&c.vendor), text_in(&c.version)));
            }
            let mut c: Class = std::mem::zeroed();
            let found = call!(self.factory, class, i, &mut c) == OK;
            found.then(|| (c.id, text_in(&c.category), text_in(&c.name), String::new(), String::new(), String::new()))
        };
        // SAFETY: on the first thread.
        let count = unsafe { call!(self.factory, count) };
        let all = (0..count.clamp(0, 10_000)).filter_map(card).filter(|c| c.1 == AUDIO_CLASS);
        all.map(|(id, _, name, kinds, vendor, version)| {
            let kinds = kinds.split('|').map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()).collect();
            (id, Card { key: written(&id), name, vendor, version, kinds, ..Card::default() })
        }).collect()
    }
}

impl serve::Library for Library {
    fn list(&self) -> Vec<Card> {
        self.cards().into_iter().map(|c| c.1).collect()
    }

    fn create(&self, key: &str) -> Result<Box<dyn serve::Plugin>, String> {
        let (id, card) = self.cards().into_iter().find(|c| c.1.key == key).ok_or("it is no longer in its library")?;
        Ok(Box::new(Plugin::new(&self.factory, &self.host, id, card)?))
    }
}

struct Plugin {
    card: Card,
    component: Com<Component>,
    processor: Com<Processor>,
    controller: Option<Com<Controller>>,
    /// The controller is another object, that starts and ends on its own.
    apart: bool,
    links: Option<(Com<Connection>, Com<Connection>)>,
    asked: Arc<Asked>,
    /// Some do not say that they hold it.
    _handler: Told,
    units: HashMap<u32, String>,
    sizes: Option<[(Vec<usize>, usize); 2]>,
    setup: Option<Setup>,
    active: bool,
    state: Arc<State>,
}

impl Plugin {
    fn new(factory: &Com<Factory>, host: &Host, id: Tuid, card: Card) -> Result<Plugin, String> {
        let make = |id: &Tuid, by: &Tuid| {
            let mut at = std::ptr::null_mut();
            // SAFETY: on the first thread; what it gives is ours.
            if unsafe { call!(factory, create, id, by, &mut at) } == OK { at } else { std::ptr::null_mut() }
        };
        // SAFETY: on the first thread, each object by the interface it was asked for; they are started before
        // anything else is asked of them.
        unsafe {
            let component = Com::<Component>::own(make(&id, &COMPONENT)).ok_or("it could not be made")?;
            if call!(component, base.initialize, host.at()) != OK {
                return Err("it did not start".into());
            }
            let ended = |why: &str| {
                call!(component, base.terminate);
                Err(why.to_owned())
            };
            let Some(processor) = component.query::<Processor>(&PROCESSOR) else { return ended("not an effect: it has no sound") };
            let (mut controller, mut apart) = (component.query::<Controller>(&CONTROLLER), false);
            if controller.is_none() {
                let mut other = Tuid::default();
                if call!(component, controller_class, &mut other) == OK {
                    controller = Com::<Controller>::own(make(&other, &CONTROLLER)).filter(|c| call!(c, base.initialize, host.at()) == OK);
                    apart = controller.is_some();
                }
            }
            let asked = Arc::<Asked>::default();
            let handler = handler(asked.clone());
            let mut links = None;
            if let Some(c) = &controller {
                call!(c, set_handler, handler.at());
                if apart {
                    links = component.query::<Connection>(&CONNECTION).zip(c.query::<Connection>(&CONNECTION));
                    if let Some((a, b)) = &links {
                        call!(a, connect, b.at());
                        call!(b, connect, a.at());
                    }
                    // The half with the settings begins where the half with the sound does.
                    if let Some(state) = kept(&component, component.f().get_state) {
                        call!(c, set_component_state, stream(state).at());
                    }
                }
            }
            let mut made = Plugin { card, component, processor, controller, apart, links, asked, _handler: handler, units: HashMap::new(), sizes: None, setup: None, active: false, state: Arc::default() };
            made.units = made.infos().map(|i| (i.id, wide_in(&i.units))).filter(|(_, u)| !u.is_empty()).collect();
            Ok(made)
        }
    }

    fn infos(&self) -> impl Iterator<Item = Box<ParamInfo>> + '_ {
        // SAFETY: on the first thread; room for what is written, where zeros are a value.
        let count = self.controller.as_ref().map_or(0, |c| unsafe { call!(c, count) });
        (0..count.clamp(0, 100_000)).filter_map(|i| unsafe {
            let c = self.controller.as_ref()?;
            let mut info: Box<ParamInfo> = Box::new(std::mem::zeroed());
            (call!(c, info, i, &mut *info) == OK).then_some(info)
        })
    }

    /// Its settings that are for people.
    fn open_infos(&self) -> impl Iterator<Item = Box<ParamInfo>> + '_ {
        // The knobs of a keyboard, that some have by the thousand.
        let keyboard = |i: &ParamInfo| i.flags & CAN_AUTOMATE == 0 && wide_in(&i.title).starts_with("MIDI CC");
        self.infos().filter(move |i| i.flags & (HIDDEN | READ_ONLY | BYPASS) == 0 && !keyboard(i))
    }

    /// Something it is told, whose echoes are nobody's doing.
    fn tell<R>(&self, f: impl FnOnce() -> R) -> R {
        self.asked.told.store(true, Ordering::Release);
        let r = f();
        self.asked.told.store(false, Ordering::Release);
        r
    }

    /// The half with the settings has these values.
    fn show_values(&self, values: &[(u32, f64)]) {
        if let Some(c) = &self.controller {
            // SAFETY: on the first thread.
            self.tell(|| for (setting, value) in values {
                unsafe { call!(c, set_value, *setting, *value) };
            });
        }
    }

    /// The sizes of its inputs or of its outputs, and which one is the main one.
    fn buses(&self, direction: i32) -> (Vec<usize>, usize) {
        let (mut sizes, mut main) = (Vec::new(), None);
        // SAFETY: on the first thread; room for what is written, where zeros are a value.
        unsafe {
            for i in 0..call!(self.component, bus_count, AUDIO, direction).clamp(0, 64) {
                let mut info: BusInfo = std::mem::zeroed();
                let known = call!(self.component, bus_info, AUDIO, direction, i, &mut info) == OK;
                sizes.push(if known { info.channels.max(0) as usize } else { 0 });
                if known && info.kind == MAIN_BUS && main.is_none() {
                    main = Some(i as usize);
                }
            }
        }
        (sizes, main.unwrap_or(0))
    }

    fn activate(&mut self) -> Result<(), String> {
        // SAFETY: on the first thread, nothing playing.
        unsafe {
            if call!(self.component, set_active, 1) < 0 {
                return Err("it did not start for this sound".into());
            }
            self.active = true;
            self.state.late.store(call!(self.processor, latency), Ordering::Release);
        }
        // What it asked for until now is done, its values given before the start may have made it ask: again
        // in the middle of the sound, it would lose what it heard.
        if self.asked.restart.swap(false, Ordering::AcqRel) && self.sizes.as_ref().is_some_and(|s| *s != [self.buses(INPUT), self.buses(OUTPUT)]) {
            return Err("it changed its channels".into());
        }
        Ok(())
    }

    fn deactivate(&mut self) {
        if std::mem::take(&mut self.active) {
            // SAFETY: on the first thread, active, its player paused or gone.
            unsafe { call!(self.component, set_active, 0) };
        }
    }

    fn player(&self, ins: Side, outs: Side, only: Option<usize>, setup: Setup) -> Vst3Player {
        let room = |side: &Side| vec![BusBuffers { channels: 0, silence: 0, buffers: std::ptr::null_mut() }; side.sizes.len()];
        Vst3Player {
            processor: self.processor.at(),
            process: self.processor.f().process,
            set_processing: self.processor.f().set_processing,
            state: self.state.clone(),
            buffers: (room(&ins), room(&outs)),
            ins,
            outs,
            only,
            setup,
            started: false,
            hands: self.asked.hands.clone(),
            moves: changes(),
            told: changes(),
            notes: no_notes(),
            stepped: self.open_infos().filter(|i| i.steps > 0).map(|i| i.id).collect(),
            last: HashMap::new(),
            points: Vec::new(),
        }
    }
}

impl serve::Plugin for Plugin {
    fn describe(&self) -> Card {
        let mut card = self.card.clone();
        let Some(c) = &self.controller else { return card };
        for i in self.open_infos() {
            let name = wide_in(&i.title);
            // SAFETY: on the first thread.
            let default = unsafe { call!(c, value, i.id) };
            let steps = i.steps.max(0) as u32;
            card.settings.push(Setting { id: i.id, name, group: String::new(), unit: wide_in(&i.units), min: 0.0, max: 1.0, default, steps, choices: Vec::new() });
        }
        // It only says for sure when it is asked to open it.
        card.window = true;
        card
    }

    fn text(&self, setting: u32, value: f64) -> Option<String> {
        let mut room: Text128 = [0; 128];
        let c = self.controller.as_ref()?;
        // SAFETY: on the first thread; room for a text of this size.
        let yes = unsafe { call!(c, to_text, setting, value, &mut room) } == OK;
        let text = wide_in(&room);
        // Its unit is apart; a text that ends by a letter has its own, or is a name.
        let unit = self.units.get(&setting).filter(|_| text.ends_with(|c: char| c.is_ascii_digit()));
        yes.then(|| unit.map_or(text.clone(), |u| if u == "%" { format!("{text}%") } else { format!("{text} {u}") }))
    }

    fn value(&self, setting: u32, text: &str) -> Option<f64> {
        let unit = self.units.get(&setting).map_or("", |u| u);
        let text = text.trim();
        let text = text.strip_suffix(unit).unwrap_or(text).trim();
        let (mut text, mut value) = (wide_to::<128>(text), 0.0);
        let c = self.controller.as_ref()?;
        // SAFETY: on the first thread; a text with its zero, and room for a number.
        let yes = unsafe { call!(c, from_text, setting, text.as_mut_ptr(), &mut value) } == OK;
        (yes && value.is_finite()).then_some(value)
    }

    fn channels(&mut self) -> Result<(usize, usize), String> {
        let (ins, outs) = (self.buses(INPUT), self.buses(OUTPUT));
        Side::new(ins.0.clone(), ins.1)?;
        Side::new(outs.0.clone(), outs.1)?;
        // Two channels, even for a sound of one: it is what they are all tried with. Some say yes to one, and
        // fall.
        let wanted = |direction: i32, (sizes, main): &(Vec<usize>, usize)| -> Vec<u64> {
            (0..sizes.len()).map(|i| {
                let mut has = 0;
                // SAFETY: on the first thread; room for a number.
                unsafe { call!(self.processor, arrangement, direction, i as i32, &mut has) };
                if i == *main { STEREO } else { has }
            }).collect()
        };
        let (mut a, mut b) = (wanted(INPUT, &ins), wanted(OUTPUT, &outs));
        // SAFETY: on the first thread, not active; as many numbers as announced.
        unsafe { call!(self.processor, set_arrangements, a.as_mut_ptr(), a.len() as i32, b.as_mut_ptr(), b.len() as i32) };
        // Whatever it answered, what it says it has is what it has.
        let sides = [self.buses(INPUT), self.buses(OUTPUT)];
        for (sizes, main) in &sides {
            Side::new(sizes.clone(), *main)?;
        }
        let sizes = (sides[0].0[sides[0].1], sides[1].0[sides[1].1]);
        self.sizes = Some(sides);
        Ok(sizes)
    }

    fn start(&mut self, sound: Sound, only: Option<usize>, values: &[(u32, f64)]) -> Result<Box<dyn Player>, String> {
        let [ins, outs] = self.sizes.clone().ok_or("it has no sound")?;
        // The voice before this one left it as it was.
        self.deactivate();
        self.state.broken.store(false, Ordering::Release);
        let mut setup = Setup { mode: if sound.live { REALTIME } else { OFFLINE }, sample_size: SAMPLE_32, max_block: MOST as i32, rate: sound.rate.into() };
        // SAFETY: on the first thread, not active.
        unsafe {
            // Twice: some only take at the next time whether they have their time.
            for _ in 0..2 {
                if call!(self.processor, setup, &mut setup) < 0 {
                    return Err("it does not take this sound".into());
                }
            }
            for (direction, (sizes, main)) in [(INPUT, &ins), (OUTPUT, &outs)] {
                for i in 0..sizes.len() {
                    call!(self.component, activate_bus, AUDIO, direction, i as i32, (i == *main).into());
                }
            }
        }
        self.setup = Some(setup);
        self.activate()?;
        let mut player = self.player(Side::new(ins.0, ins.1)?, Side::new(outs.0, outs.1)?, only, setup);
        if !values.is_empty() {
            // The half with the sound only takes values with a block: some silence (it could be of no sample
            // at all, but some fall then). Started again, it begins by them rather than going from its own to
            // these at the first moment.
            set_moves(&player.moves, values.iter().map(|&(setting, value)| (setting, 0, value)));
            player.last.extend(values.iter().copied());
            player.process(0, Pulse::default(), 256)?;
            player.pause();
            self.show_values(values);
            self.deactivate();
            self.activate()?;
        }
        Ok(Box::new(player))
    }

    fn renew(&mut self) -> Result<(), String> {
        self.deactivate();
        // It may have asked because its inputs or outputs are others: its rooms no longer fit.
        if self.sizes.as_ref().is_some_and(|s| *s != [self.buses(INPUT), self.buses(OUTPUT)]) {
            self.state.broken.store(true, Ordering::Release);
            return Err("it changed its channels".into());
        }
        self.activate().inspect_err(|_| self.state.broken.store(true, Ordering::Release))
    }

    fn tend(&mut self) -> bool {
        self.asked.restart.swap(false, Ordering::AcqRel) && self.setup.is_some()
    }

    fn rest(&self) -> Duration {
        Duration::from_millis(50)
    }

    fn hands(&self) -> &Arc<Hands> {
        &self.asked.hands
    }

    fn values(&self) -> Vec<(u32, f64)> {
        let Some(c) = &self.controller else { return Vec::new() };
        // SAFETY: on the first thread.
        self.open_infos().map(|i| (i.id, unsafe { call!(c, value, i.id) })).filter(|v| v.1.is_finite()).collect()
    }

    /// What each of its halves keeps, the one with the sound first, with how long it is.
    fn save(&self) -> Option<Vec<u8>> {
        let sound = kept(&self.component, self.component.f().get_state);
        let settings = self.controller.as_ref().and_then(|c| kept(c, c.f().get_state));
        if sound.is_none() && settings.is_none() {
            return None;
        }
        let sound = sound.unwrap_or_default();
        let mut all = HALVES.to_vec();
        all.extend((sound.len() as u32).to_le_bytes());
        all.extend(sound);
        all.extend(settings.unwrap_or_default());
        Some(all)
    }

    fn load(&mut self, state: &[u8]) -> Result<(), String> {
        let halves = state.strip_prefix(HALVES).and_then(|s| s.split_first_chunk::<4>()).and_then(|(n, s)| s.split_at_checked(u32::from_le_bytes(*n) as usize));
        let (sound, settings) = halves.ok_or("what it kept is damaged")?;
        // SAFETY: on the first thread; what they read is there as long as they hold it.
        self.tell(|| unsafe {
            let yes = sound.is_empty() || call!(self.component, set_state, stream(sound.to_vec()).at()) == OK;
            if let Some(c) = &self.controller {
                if self.apart && !sound.is_empty() {
                    call!(c, set_component_state, stream(sound.to_vec()).at());
                }
                if !settings.is_empty() {
                    call!(c, set_state, stream(settings.to_vec()).at());
                }
            }
            if yes { Ok(()) } else { Err("it does not take back what it gave to keep".into()) }
        })
    }

    fn face(&self) -> Result<Rc<dyn Face>, String> {
        let c = self.controller.as_ref().ok_or(NO_WINDOW)?;
        // SAFETY: on the first thread; what it gives is ours.
        let view = unsafe { Com::<PlugView>::own(call!(c, create_view, EDITOR.as_ptr())) }.ok_or(NO_WINDOW)?;
        // SAFETY: the same; the frame is there as long as the view.
        unsafe {
            if call!(view, is_supported, HWND.as_ptr()) != OK {
                return Err(NO_WINDOW.into());
            }
            let around = around();
            call!(view, set_frame, around.at());
            Ok(Rc::new(Vst3Face { scale: view.query::<ContentScale>(&CONTENT_SCALE), view, around, there: Cell::new(false) }))
        }
    }

    fn show(&mut self, values: &[(u32, f64)]) {
        self.show_values(values);
    }
}

/// What begins the two halves of what a plug-in keeps.
const HALVES: &[u8] = b"vst3";

/// Its window. All of it is for the first thread.
struct Vst3Face {
    scale: Option<Com<ContentScale>>,
    view: Com<PlugView>,
    around: Held<PlugFrame, Around>,
    /// It is in our frame.
    there: Cell<bool>,
}

fn rect([w, h]: [i32; 2]) -> ViewRect {
    ViewRect { left: 0, top: 0, right: w, bottom: h }
}

impl Face for Vst3Face {
    fn scale(&self, scale: f64) -> bool {
        // SAFETY: on the first thread.
        self.scale.as_ref().is_some_and(|s| unsafe { call!(s, set_scale, scale as f32) } == OK)
    }

    fn size(&self) -> Option<[i32; 2]> {
        let mut r = ViewRect::default();
        // SAFETY: the same; room for what is written.
        let yes = unsafe { call!(self.view, size, &mut r) } == OK;
        let size = [r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top)];
        (yes && size[0] > 0 && size[1] > 0).then_some(size)
    }

    fn can_resize(&self) -> bool {
        // SAFETY: the same.
        unsafe { call!(self.view, can_resize) == OK }
    }

    fn fit(&self, size: [i32; 2]) -> [i32; 2] {
        let mut r = rect(size);
        // SAFETY: the same.
        let yes = unsafe { call!(self.view, check_size, &mut r) } == OK;
        let fit = [r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top)];
        if yes && fit[0] > 0 && fit[1] > 0 { fit } else { size }
    }

    fn resize(&self, size: [i32; 2]) {
        // SAFETY: the same.
        unsafe { call!(self.view, on_size, &mut rect(size)) };
    }

    fn attach(&self, window: isize, _: &str) -> Result<(), String> {
        self.around.0.store(window, Ordering::Release);
        // SAFETY: the same; a window of ours, there until the view is taken away from it.
        if unsafe { call!(self.view, attached, window as *mut c_void, HWND.as_ptr()) } != OK {
            return Err("it could not make its window".into());
        }
        self.there.set(true);
        Ok(())
    }

    fn detach(&self) {
        self.around.0.store(0, Ordering::Release);
        // SAFETY: the same.
        unsafe {
            call!(self.view, set_frame, std::ptr::null_mut());
            if self.there.take() {
                call!(self.view, removed);
            }
        }
    }
}

impl Drop for Vst3Face {
    fn drop(&mut self) {
        self.detach();
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.deactivate();
        // SAFETY: on the first thread, its player gone: undone in the other order.
        unsafe {
            if let Some((a, b)) = &self.links {
                call!(a, disconnect, b.at());
                call!(b, disconnect, a.at());
            }
            if let Some(c) = &self.controller {
                call!(c, set_handler, std::ptr::null_mut());
                if self.apart {
                    call!(c, base.terminate);
                }
            }
            call!(self.component, base.terminate);
        }
    }
}

struct Vst3Player {
    processor: *mut c_void,
    process: unsafe extern "system" fn(*mut c_void, *mut Data) -> i32,
    set_processing: unsafe extern "system" fn(*mut c_void, u8) -> i32,
    state: Arc<State>,
    ins: Side,
    outs: Side,
    buffers: (Vec<BusBuffers>, Vec<BusBuffers>),
    only: Option<usize>,
    setup: Setup,
    started: bool,
    hands: Arc<Hands>,
    /// The settings that move, and those that it says do.
    moves: Held<Changes, Moves>,
    told: Held<Changes, Moves>,
    notes: Held<EventList, ()>,
    /// Those with nothing between two of their values.
    stepped: HashSet<u32>,
    /// The last value that each setting was given.
    last: HashMap<u32, f64>,
    points: Vec<(u32, i32, f64)>,
}

/// The changes of the samples `at` to `at + n` of a block, as VST 3 reads them: a setting goes straight from one
/// point to the next, and from what it was at the start of the block to its first one. What stays the same for a
/// while, and then moves, needs a point where it begins to.
fn steps(changes: &[Change], at: usize, n: usize, stepped: &HashSet<u32>, last: &mut HashMap<u32, f64>, to: &mut Vec<(u32, i32, f64)>) {
    let mut before: HashMap<u32, i32> = HashMap::new();
    for c in changes.iter().filter(|c| (at..at + n).contains(&(c.at as usize))) {
        let here = (c.at as usize - at) as i32;
        // What moves is told every so many samples, what jumps at its very sample.
        let from = (here - if stepped.contains(&c.setting) { 1 } else { STEP as i32 }).max(0);
        let was = last.insert(c.setting, c.value);
        if let Some(was) = was.filter(|_| from < here && before.get(&c.setting).is_none_or(|b| *b < from)) {
            to.push((c.setting, from, was));
        }
        before.insert(c.setting, here);
        to.push((c.setting, here, c.value));
    }
}

// SAFETY: its pointers are to its own rooms and to the plug-in, which outlives it ([`crate::serve`]) and
// expects its sound from another thread than the first.
unsafe impl Send for Vst3Player {}

impl Vst3Player {
    /// The rooms and the moves are ready: `n` samples go through, from the sample `start` of the timeline.
    fn process(&mut self, start: i64, pulse: Pulse, n: usize) -> Result<(), String> {
        if !std::mem::replace(&mut self.started, true) {
            // SAFETY: the plug-in active. Many do not answer: it is not one that can fail.
            unsafe { (self.set_processing)(self.processor, 1) };
        }
        for (side, buffers, quiet) in [(&mut self.ins, &mut self.buffers.0, true), (&mut self.outs, &mut self.buffers.1, false)] {
            let main = side.main;
            for (i, ((channels, places), b)) in side.ports().zip(buffers).enumerate() {
                let silence = if quiet && i != main { u64::MAX.checked_shr(64 - channels as u32).unwrap_or(0) } else { 0 };
                *b = BusBuffers { channels: channels as i32, silence, buffers: places };
            }
        }
        set_moves(&self.told, std::iter::empty());
        let bar = f64::from(pulse.bar);
        let mut context = Context {
            state: PLAYING | MUSIC_TIME_VALID | TEMPO_VALID | BAR_VALID | SIGNATURE_VALID | CONTINUOUS_VALID,
            rate: self.setup.rate,
            samples: start,
            continuous: start,
            music: pulse.beat,
            bar: (pulse.beat / bar).floor() * bar,
            tempo: pulse.tempo,
            signature_num: pulse.bar as i32,
            signature_denom: 4,
            ..Context::default()
        };
        let mut data = Data {
            mode: self.setup.mode,
            sample_size: SAMPLE_32,
            frames: n as i32,
            inputs_count: self.buffers.0.len() as i32,
            outputs_count: self.buffers.1.len() as i32,
            inputs: self.buffers.0.as_mut_ptr(),
            outputs: self.buffers.1.as_mut_ptr(),
            in_changes: self.moves.at(),
            out_changes: self.told.at(),
            in_events: self.notes.at(),
            out_events: self.notes.at(),
            context: &mut context,
        };
        // SAFETY: the plug-in active and playing; rooms of `MOST` samples for all the channels it has.
        let done = without_tiny_numbers(|| unsafe { (self.process)(self.processor, &mut data) });
        if done < 0 {
            return Err("it could not play".into());
        }
        if self.hands.is_watched() {
            // Its needles, for the half that shows them.
            last_moves(&self.told).into_iter().for_each(|(setting, value)| self.hands.show(setting, value));
        }
        Ok(())
    }
}

impl Player for Vst3Player {
    fn play(&mut self, block: &mut Block, changes: &[Change], at: usize, n: usize) -> Result<(), String> {
        self.state.check()?;
        self.ins.silence();
        self.outs.silence();
        give(&block.sound, at, n, self.only, &mut self.ins);
        // What its window gave comes first: nothing else moves these.
        let mut points = std::mem::take(&mut self.points);
        points.clear();
        for (setting, value) in self.hands.asides() {
            points.push((setting, 0, value));
            self.last.insert(setting, value);
        }
        steps(changes, at, n, &self.stepped, &mut self.last, &mut points);
        set_moves(&self.moves, points.iter().copied());
        self.points = points;
        self.process(block.start + at as i64, block.pulse.after(at as f64 / self.setup.rate), n)?;
        take(&mut self.outs, at, n, self.only, &mut block.sound);
        Ok(())
    }

    fn idle(&mut self, changes: &[Change]) -> Result<(), String> {
        let asides = self.hands.asides();
        if (changes.is_empty() && asides.is_empty()) || self.state.check().is_err() {
            return Ok(());
        }
        self.ins.silence();
        self.outs.silence();
        // The half with the sound only takes values with a block: some silence, that nobody hears.
        let all: Vec<(u32, f64)> = asides.into_iter().chain(changes.iter().map(|c| (c.setting, c.value))).collect();
        self.last.extend(all.iter().copied());
        set_moves(&self.moves, all.into_iter().map(|(setting, value)| (setting, 0, value)));
        self.process(0, Pulse::default(), 256)
    }

    fn forget(&mut self) -> bool {
        // It only forgets for sure when it is started again.
        false
    }

    fn pause(&mut self) {
        if std::mem::take(&mut self.started) {
            // SAFETY: it was playing.
            unsafe { (self.set_processing)(self.processor, 0) };
        }
    }

    fn late(&self) -> u32 {
        self.state.late.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_stays_the_same_and_then_moves_begins_to_where_it_does() {
        let change = |at, setting, value| Change { at, setting, value };
        let (stepped, mut last, mut points) = (HashSet::from([2]), HashMap::from([(1, 0.5), (2, 0.0)]), Vec::new());
        let changes = [change(256, 1, 0.6), change(300, 2, 1.0), change(320, 1, 0.7), change(3000, 1, 0.1), change(3000, 2, 0.0), change(4096, 1, 0.2)];
        let mut given = |at, n| {
            points.clear();
            steps(&changes, at, n, &stepped, &mut last, &mut points);
            points.clone()
        };
        // The number goes from where it was a step earlier, the switch jumps from one sample to the next.
        let first = [(1, 192, 0.5), (1, 256, 0.6), (2, 299, 0.0), (2, 300, 1.0), (1, 320, 0.7), (1, 2936, 0.7), (1, 3000, 0.1), (2, 2999, 1.0), (2, 3000, 0.0)];
        assert_eq!(given(0, 4096), first);
        // At the first sample of the next part, it is there already.
        assert_eq!(given(4096, 4096), [(1, 0, 0.2)]);
        assert_eq!(given(8192, 4096), []);
        // Nothing is said of what was never given.
        points.clear();
        steps(&[change(10, 9, 1.0)], 0, 64, &stepped, &mut last, &mut points);
        assert_eq!(points, [(9, 10, 1.0)]);
        // Nearer than a step to the start: from there.
        points.clear();
        steps(&[change(10, 9, 0.0)], 0, 64, &stepped, &mut last, &mut points);
        assert_eq!(points, [(9, 0, 1.0), (9, 10, 0.0)]);
    }
}
