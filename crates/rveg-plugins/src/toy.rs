//! Plug-ins made here, for the tests: a library of each kind without any file, whose plug-ins do little, or
//! do wrong. They go through the same doors as the others. Only with [`TOY`], and for a library named `toy`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::clap::{self, Descriptor, Entry};
use crate::com::Ours;
use crate::serve::lock;
use crate::toy_panel::{Body, Panel, at_scale};
use crate::vst3::{self, Tuid, tuid};

/// Set by the tests.
pub const TOY: &str = "RUSTYVEG_PLUGIN_TOY";
/// Its value for those who have no time to wait for one that hangs: it does not.
pub const PATIENT: &str = "none hangs";
/// The same, and their windows do things by themselves, at random.
pub const RESTLESS: &str = "none hangs, all are restless";

/// The first one says what it is told of the music instead of playing it: the tempo, the beat, the beats of a bar, and
/// whether it has all its time.
pub const TELLS: &str = "the first one tells";
/// The one that falls does so once for each file of this name: it makes it. Without it, each time.
pub const ONCE: &str = "RUSTYVEG_PLUGIN_TOY_ONCE";

/// Proof that it was asked for.
#[derive(Clone, Copy)]
pub struct Toy(());

pub fn asked(path: &Path) -> Option<Toy> {
    (path.file_stem().is_some_and(|n| n == "toy") && std::env::var_os(TOY).is_some()).then_some(Toy(()))
}

#[derive(Clone, Copy, PartialEq)]
enum Does {
    /// What its settings say.
    Gain,
    /// The same, for a sound of one channel.
    Mono,
    /// It adds what it hears beside, which must be silence. It has no window.
    Side,
    /// It answers what is not a number. Its window does not know about large screens.
    Nonsense,
    /// It falls after a while.
    Falls,
    /// It no longer answers after a while.
    Hangs,
    /// It falls as soon as it is made.
    Fragile,
    /// It has nothing to listen to.
    Synth,
}

const ALL: [(Does, &CStr, &CStr); 8] = [
    (Does::Gain, c"toy.gain", c"Toy Gain"),
    (Does::Mono, c"toy.mono", c"Toy Mono"),
    (Does::Side, c"toy.side", c"Toy Side"),
    (Does::Nonsense, c"toy.nonsense", c"Toy Nonsense"),
    (Does::Falls, c"toy.falls", c"Toy That Falls"),
    (Does::Hangs, c"toy.hangs", c"Toy That Hangs"),
    (Does::Fragile, c"toy.fragile", c"Toy Too Fragile"),
    (Does::Synth, c"toy.synth", c"Toy Synth"),
];

struct Knob {
    id: u32,
    name: &'static CStr,
    min: f64,
    max: f64,
    steps: u32,
    names: &'static [&'static str],
    hidden: bool,
}

const GAIN: u32 = 7;
const AHEAD: u32 = 11;
const SHAPE: u32 = 13;
const MUTED: u32 = 17;
/// Half as loud when it is 1; only its window changes it.
const HIDDEN: u32 = 19;

const KNOBS: [Knob; 5] = [
    Knob { id: GAIN, name: c"Gain", min: -60.0, max: 24.0, steps: 0, names: &[], hidden: false },
    Knob { id: AHEAD, name: c"Look ahead", min: 0.0, max: 2048.0, steps: 2048, names: &[], hidden: false },
    Knob { id: SHAPE, name: c"Shape", min: 0.0, max: 2.0, steps: 2, names: &["Plain", "Upside down", "Silent"], hidden: false },
    Knob { id: MUTED, name: c"Muted", min: 0.0, max: 1.0, steps: 1, names: &["Off", "On"], hidden: false },
    Knob { id: HIDDEN, name: c"Not for you", min: 0.0, max: 1.0, steps: 0, names: &[], hidden: true },
];

impl Knob {
    fn text(&self, value: f64) -> String {
        match self.names.get(value.round() as usize) {
            Some(name) => (*name).to_owned(),
            None if self.steps > 0 => format!("{value:.0}"),
            None => format!("{value:.2}"),
        }
    }
}

fn knob(id: u32) -> Option<&'static Knob> {
    KNOBS.iter().find(|k| k.id == id)
}

/// What its window does all at once.
const PRESET: [(u32, f64); 3] = [(GAIN, -6.0), (SHAPE, 1.0), (MUTED, 0.0)];

/// Its values, that all threads may read.
#[derive(Default)]
struct Values([AtomicU64; KNOBS.len()]);

impl Values {
    fn set(&self, id: u32, value: f64) -> bool {
        let Some(i) = KNOBS.iter().position(|k| k.id == id) else { return false };
        self.0[i].store(value.to_bits(), Ordering::Release);
        true
    }

    fn get(&self, id: u32) -> f64 {
        KNOBS.iter().position(|k| k.id == id).map_or(0.0, |i| f64::from_bits(self.0[i].load(Ordering::Acquire)))
    }

    /// What it gives to keep.
    fn bytes(&self) -> Vec<u8> {
        self.0.iter().flat_map(|v| v.load(Ordering::Acquire).to_le_bytes()).collect()
    }

    fn take(&self, bytes: &[u8]) -> bool {
        let whole = bytes.len() == 8 * KNOBS.len();
        if whole {
            self.0.iter().zip(bytes.chunks_exact(8)).for_each(|(v, b)| v.store(u64::from_le_bytes(std::array::from_fn(|i| b[i])), Ordering::Release));
        }
        whole
    }
}

/// A toy at work, whatever its kind.
struct Core {
    does: Does,
    values: Arc<Values>,
    /// By how much it was late when it was started.
    late: usize,
    behind: Vec<VecDeque<f32>>,
    heard: u64,
    rate: f64,
    offline: bool,
    /// The tempo, the beat and the beats of a bar, at the first sample of what it is given.
    music: [f64; 3],
}

impl Core {
    fn new(does: Does) -> Core {
        if does == Does::Fragile {
            fall();
        }
        Core { does, values: Arc::default(), late: 0, behind: Vec::new(), heard: 0, rate: 0.0, offline: false, music: [0.0; 3] }
    }

    fn get(&self, id: u32) -> f64 {
        self.values.get(id)
    }

    fn start(&mut self) {
        self.late = self.get(AHEAD) as usize;
        self.forget();
    }

    fn forget(&mut self) {
        self.behind = vec![VecDeque::from(vec![0.0; self.late]); 2];
    }

    fn sizes(&self, input: bool) -> &'static [usize] {
        match (self.does, input) {
            (Does::Synth, true) => &[],
            (Does::Mono, _) => &[1],
            (Does::Side, true) => &[2, 2],
            _ => &[2],
        }
    }

    /// `n` samples from the channels of its inputs, one after another, to those of its output.
    ///
    /// # Safety
    /// As many channels as [`Core::sizes`] says, of `n` samples each.
    unsafe fn play(&mut self, ins: &[*mut f32], outs: &[*mut f32], from: usize, to: usize) {
        self.heard += (to - from) as u64;
        let told = std::env::var_os(TOY);
        if self.does == Does::Gain && told.as_ref().is_some_and(|v| v == TELLS) {
            let [tempo, beat, bar] = self.music;
            for i in from..to {
                let x = [tempo, beat + i as f64 / self.rate * tempo / 60.0, bar, f64::from(u8::from(self.offline))][i % 4];
                outs.iter().for_each(|out| unsafe { out.add(i).write(x as f32) });
            }
            return;
        }
        if self.heard > 2000 {
            match self.does {
                Does::Falls if std::env::var_os(ONCE).is_none_or(|file| std::fs::File::create_new(file).is_ok()) => fall(),
                Does::Hangs if told.is_none_or(|v| v != PATIENT && v != RESTLESS) => loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                },
                _ => {}
            }
        }
        let gain = 10f64.powf(self.get(GAIN) / 20.0) as f32 * [1.0, -1.0, 0.0][self.get(SHAPE) as usize % 3] * if self.get(MUTED) > 0.5 { 0.0 } else { 1.0 } * (1.0 - self.get(HIDDEN) as f32 / 2.0);
        for (ch, out) in outs.iter().enumerate() {
            for i in from..to {
                let x: f32 = ins.iter().skip(ch).step_by(outs.len()).map(|x| unsafe { *x.add(i) }).sum();
                self.behind[ch].push_back(x);
                let x = self.behind[ch].pop_front().unwrap_or(0.0) * gain;
                unsafe { out.add(i).write(if self.does == Does::Nonsense && i % 2 == 0 { f32::NAN } else { x }) };
            }
        }
    }
}

/// What a plug-in with a mistake does.
fn fall() {
    // SAFETY: none: nothing is there, and Windows ends the program.
    unsafe { std::ptr::without_provenance_mut::<u8>(8).write_volatile(1) };
}

fn letters(name: &[c_char]) -> usize {
    name.len()
}

/// Writes a text and its zero in a place of a given size.
fn write_text(to: &mut [c_char], text: &[u8]) {
    let n = text.len().min(letters(to) - 1);
    to.iter_mut().zip(&text[..n]).for_each(|(to, c)| *to = *c as c_char);
    to[n] = 0;
}

// ---- CLAP ---------------------------------------------------------------------------------------

/// A plug-in and what it is made of.
#[repr(C)]
struct Clap {
    plugin: clap::Plugin,
    host: *const clap::Host,
    does: Does,
    values: Arc<Values>,
    core: Mutex<Core>,
    /// What was done in its window, for the thread of the sound to tell.
    told: Mutex<Vec<Told>>,
    window: ClapWindow,
}

enum Told {
    Begin(u32),
    Value(u32, f64),
    End(u32),
}

/// For the first thread.
#[derive(Default)]
struct ClapWindow {
    scale: Cell<f64>,
    size: Cell<[i32; 2]>,
    panel: RefCell<Option<Panel>>,
}

/// The descriptors, whose pointers are to constants.
struct Descriptors([Descriptor; ALL.len()]);

// SAFETY: nothing in them ever changes.
unsafe impl Sync for Descriptors {}

struct Features([*const c_char; 2]);

// SAFETY: the same.
unsafe impl Sync for Features {}

static EFFECT: Features = Features([c"audio-effect".as_ptr(), std::ptr::null()]);
static SYNTH: Features = Features([c"instrument".as_ptr(), std::ptr::null()]);

static DESCRIPTORS: Descriptors = {
    const fn one(i: usize) -> Descriptor {
        let (does, id, name) = ALL[i];
        let features = if matches!(does, Does::Synth) { &SYNTH } else { &EFFECT };
        Descriptor {
            version: clap::VERSION,
            id: id.as_ptr(),
            name: name.as_ptr(),
            vendor: c"Rustyveg".as_ptr(),
            url: std::ptr::null(),
            manual_url: std::ptr::null(),
            support_url: std::ptr::null(),
            plugin_version: c"1.0".as_ptr(),
            description: std::ptr::null(),
            features: (&raw const features.0).cast(),
        }
    }
    Descriptors([one(0), one(1), one(2), one(3), one(4), one(5), one(6), one(7)])
};

impl Toy {
    pub fn clap_entry(self) -> *const Entry {
        unsafe extern "C" fn init(_: *const c_char) -> clap::Yes {
            1
        }
        unsafe extern "C" fn factory(id: *const c_char) -> *const c_void {
            static FACTORY: clap::Factory = clap::Factory { count: Some(count), descriptor: Some(descriptor), create: Some(create) };
            if unsafe { CStr::from_ptr(id) } == clap::FACTORY { std::ptr::from_ref(&FACTORY).cast() } else { std::ptr::null() }
        }
        unsafe extern "C" fn count(_: *const clap::Factory) -> u32 {
            ALL.len() as u32
        }
        unsafe extern "C" fn descriptor(_: *const clap::Factory, i: u32) -> *const Descriptor {
            &DESCRIPTORS.0[i as usize]
        }
        static ENTRY: Entry = Entry { version: clap::VERSION, init: Some(init), deinit: None, get_factory: Some(factory) };
        &ENTRY
    }
}

/// # Safety
/// `plugin` was made by [`create`].
unsafe fn made<'a>(plugin: *const clap::Plugin) -> &'a Clap {
    unsafe { &*(*plugin).data.cast::<Clap>() }
}

unsafe extern "C" fn create(_: *const clap::Factory, host: *const clap::Host, id: *const c_char) -> *const clap::Plugin {
    unsafe extern "C" fn init(_: *const clap::Plugin) -> clap::Yes {
        1
    }
    unsafe extern "C" fn destroy(plugin: *const clap::Plugin) {
        // SAFETY: made below, for the last time.
        drop(unsafe { Box::from_raw((*plugin).data.cast::<Clap>()) });
    }
    unsafe extern "C" fn activate(plugin: *const clap::Plugin, rate: f64, _: u32, _: u32) -> clap::Yes {
        let mut core = lock(&unsafe { made(plugin) }.core);
        core.rate = rate;
        core.start();
        1
    }
    unsafe extern "C" fn nothing(_: *const clap::Plugin) {}
    unsafe extern "C" fn reset(plugin: *const clap::Plugin) {
        lock(&unsafe { made(plugin) }.core).forget();
    }
    let Some(i) = ALL.iter().position(|a| a.1 == unsafe { CStr::from_ptr(id) }) else { return std::ptr::null() };
    let plugin = clap::Plugin {
        descriptor: &DESCRIPTORS.0[i],
        data: std::ptr::null_mut(),
        init: Some(init),
        destroy: Some(destroy),
        activate: Some(activate),
        deactivate: Some(nothing),
        start_processing: Some(init),
        stop_processing: Some(nothing),
        reset: Some(reset),
        process: Some(clap_process),
        get_extension: Some(extension),
        on_main_thread: Some(nothing),
    };
    let core = Core::new(ALL[i].0);
    let toy = Box::into_raw(Box::new(Clap { plugin, host, does: ALL[i].0, values: core.values.clone(), core: core.into(), told: Mutex::default(), window: ClapWindow::default() }));
    // SAFETY: just made.
    unsafe {
        (*toy).plugin.data = toy.cast();
        &raw const (*toy).plugin
    }
}

/// The settings that move, up to the sample `at`.
unsafe fn follow(toy: &Clap, events: *const clap::InEvents, next: &mut u32, at: u32) {
    let was = toy.values.get(AHEAD);
    unsafe {
        let events = &*events;
        let (Some(size), Some(get)) = (events.size, events.get) else { return };
        while *next < size(events) {
            let e = get(events, *next);
            if (*e).time > at {
                break;
            }
            if (*e).kind == clap::EVENT_PARAM_VALUE {
                let e = &*e.cast::<clap::ParamValue>();
                toy.values.set(e.param, e.value);
            }
            *next += 1;
        }
        // Late by another time: it has to be started again.
        if toy.values.get(AHEAD) != was {
            if let Some(restart) = (*toy.host).request_restart {
                restart(toy.host);
            }
        }
    }
}

/// What was done in its window is told.
unsafe fn tell(toy: &Clap, to: *const clap::OutEvents) {
    let Some(push) = (unsafe { (*to).try_push }) else { return };
    for told in lock(&toy.told).drain(..) {
        let header = |kind, size: usize| clap::EventHeader { size: size as u32, time: 0, space: 0, kind, flags: 0 };
        let gesture = |kind, param| {
            let e = clap::Gesture { header: header(kind, size_of::<clap::Gesture>()), param };
            unsafe { push(to, &e.header) }
        };
        match told {
            Told::Begin(id) => gesture(clap::EVENT_GESTURE_BEGIN, id),
            Told::End(id) => gesture(clap::EVENT_GESTURE_END, id),
            Told::Value(param, value) => {
                let e = clap::ParamValue { header: header(clap::EVENT_PARAM_VALUE, size_of::<clap::ParamValue>()), param, cookie: std::ptr::null_mut(), note: -1, port: -1, channel: -1, key: -1, value };
                unsafe { push(to, &e.header) }
            }
        };
    }
}

unsafe extern "C" fn clap_process(plugin: *const clap::Plugin, process: *const clap::Process) -> i32 {
    unsafe {
        let (toy, p) = (made(plugin), &*process);
        let channels = |b: *const clap::Buffer, n: u32| -> Vec<*mut f32> {
            (0..n as usize).flat_map(|i| (0..(*b.add(i)).channels as usize).map(move |c| *(*b.add(i)).data32.add(c))).collect()
        };
        let (ins, outs) = (channels(p.inputs, p.inputs_count), channels(p.outputs, p.outputs_count));
        let (mut next, mut core) = (0, lock(&toy.core));
        let t = &*p.transport;
        // The start of the bar is one, and the beat is in it.
        let right = t.bar_start <= t.beats && t.bar_start == (t.bar_number as f64 * f64::from(t.signature_num) * clap::ONE) as i64;
        core.music = [t.tempo, t.beats as f64 / clap::ONE, if right { t.signature_num.into() } else { -1.0 }];
        tell(toy, p.out_events);
        for i in 0..p.frames {
            follow(toy, p.in_events, &mut next, i);
            core.play(&ins, &outs, i as usize, i as usize + 1);
        }
    }
    1
}

unsafe extern "C" fn extension(plugin: *const clap::Plugin, id: *const c_char) -> *const c_void {
    unsafe extern "C" fn count(_: *const clap::Plugin) -> u32 {
        KNOBS.len() as u32
    }
    unsafe extern "C" fn info(_: *const clap::Plugin, i: u32, to: *mut clap::ParamInfo) -> clap::Yes {
        let k = &KNOBS[i as usize];
        let to = unsafe { &mut *to };
        to.id = k.id;
        to.flags = clap::AUTOMATABLE | if k.steps > 0 { clap::STEPPED } else { 0 } | if k.hidden { clap::HIDDEN } else { 0 };
        write_text(&mut to.name, k.name.to_bytes());
        write_text(&mut to.module, b"/Main");
        (to.min, to.max, to.default) = (k.min, k.max, 0.0);
        1
    }
    unsafe extern "C" fn value(plugin: *const clap::Plugin, id: u32, to: *mut f64) -> clap::Yes {
        unsafe { to.write(made(plugin).values.get(id)) };
        knob(id).is_some().into()
    }
    unsafe extern "C" fn to_text(_: *const clap::Plugin, id: u32, value: f64, to: *mut c_char, size: u32) -> clap::Yes {
        let Some(k) = knob(id) else { return 0 };
        let text = if id == GAIN { format!("{value:.2} dB") } else { k.text(value) };
        write_text(unsafe { std::slice::from_raw_parts_mut(to, size as usize) }, text.as_bytes());
        1
    }
    unsafe extern "C" fn from_text(_: *const clap::Plugin, _: u32, text: *const c_char, to: *mut f64) -> clap::Yes {
        let text = unsafe { clap::text(text) };
        let number = text.trim_end_matches("dB").trim().parse::<f64>();
        number.map(|n| unsafe { to.write(n) }).is_ok().into()
    }
    unsafe extern "C" fn flush(plugin: *const clap::Plugin, events: *const clap::InEvents, to: *const clap::OutEvents) {
        unsafe {
            follow(made(plugin), events, &mut 0, u32::MAX);
            tell(made(plugin), to);
        }
    }
    unsafe extern "C" fn ports(plugin: *const clap::Plugin, input: clap::Yes) -> u32 {
        lock(&unsafe { made(plugin) }.core).sizes(input != 0).len() as u32
    }
    unsafe extern "C" fn port(plugin: *const clap::Plugin, i: u32, input: clap::Yes, to: *mut clap::PortInfo) -> clap::Yes {
        let to = unsafe { &mut *to };
        to.id = i;
        to.channels = lock(&unsafe { made(plugin) }.core).sizes(input != 0)[i as usize] as u32;
        to.flags = if i == 0 { clap::MAIN_PORT } else { 0 };
        to.in_place = clap::INVALID;
        1
    }
    unsafe extern "C" fn late(plugin: *const clap::Plugin) -> u32 {
        lock(&unsafe { made(plugin) }.core).late as u32
    }
    unsafe extern "C" fn save(plugin: *const clap::Plugin, to: *const clap::OutStream) -> clap::Yes {
        // In small pieces, as some do.
        let bytes = unsafe { made(plugin) }.values.bytes();
        bytes.chunks(7).all(|b| unsafe { (*to).write.is_some_and(|f| f(to, b.as_ptr().cast(), b.len() as u64) == b.len() as i64) }).into()
    }
    unsafe extern "C" fn load(plugin: *const clap::Plugin, from: *const clap::InStream) -> clap::Yes {
        let mut bytes = Vec::new();
        loop {
            let mut some = [0u8; 9];
            match unsafe { (*from).read.map_or(-1, |f| f(from, some.as_mut_ptr().cast(), 9)) } {
                0 => break,
                n if n > 0 => bytes.extend(&some[..n as usize]),
                _ => return 0,
            }
        }
        unsafe { made(plugin) }.values.take(&bytes).into()
    }
    static STATE: clap::PluginState = clap::PluginState { save: Some(save), load: Some(load) };
    static PARAMS: clap::PluginParams = clap::PluginParams { count: Some(count), info: Some(info), value: Some(value), to_text: Some(to_text), from_text: Some(from_text), flush: Some(flush) };
    static PORTS: clap::PluginPorts = clap::PluginPorts { count: Some(ports), get: Some(port) };
    static LATE: clap::PluginLatency = clap::PluginLatency { get: Some(late) };
    unsafe extern "C" fn render(plugin: *const clap::Plugin, mode: i32) -> clap::Yes {
        lock(&unsafe { made(plugin) }.core).offline = mode == clap::RENDER_OFFLINE;
        1
    }
    static RENDER: clap::PluginRender = clap::PluginRender { has_hard_realtime_requirement: None, set: Some(render) };
    match unsafe { CStr::from_ptr(id) } {
        id if id == clap::PARAMS => std::ptr::from_ref(&PARAMS).cast(),
        id if id == clap::AUDIO_PORTS => std::ptr::from_ref(&PORTS).cast(),
        id if id == clap::LATENCY => std::ptr::from_ref(&LATE).cast(),
        id if id == clap::STATE => std::ptr::from_ref(&STATE).cast(),
        id if id == clap::RENDER => std::ptr::from_ref(&RENDER).cast(),
        id if id == clap::GUI && unsafe { made(plugin) }.does != Does::Side => std::ptr::from_ref(&CLAP_WINDOW).cast(),
        _ => std::ptr::null(),
    }
}

static CLAP_WINDOW: clap::PluginGui = {
    use clap::{Plugin, Yes};
    unsafe extern "C" fn can(_: *const Plugin, api: *const c_char, floats: Yes) -> Yes {
        (floats == 0 && unsafe { CStr::from_ptr(api) } == clap::WIN32).into()
    }
    unsafe extern "C" fn create(plugin: *const Plugin, _: *const c_char, _: Yes) -> Yes {
        let w = &unsafe { made(plugin) }.window;
        w.scale.set(1.0);
        w.size.set(at_scale(1.0));
        1
    }
    unsafe extern "C" fn destroy(plugin: *const Plugin) {
        drop(unsafe { made(plugin) }.window.panel.take());
    }
    unsafe extern "C" fn scale(plugin: *const Plugin, scale: f64) -> Yes {
        let toy = unsafe { made(plugin) };
        let knows = toy.does != Does::Nonsense;
        if knows {
            toy.window.scale.set(scale);
            toy.window.size.set(at_scale(scale));
        }
        knows.into()
    }
    unsafe extern "C" fn size(plugin: *const Plugin, w: *mut u32, h: *mut u32) -> Yes {
        let [a, b] = unsafe { made(plugin) }.window.size.get();
        unsafe {
            w.write(a as u32);
            h.write(b as u32);
        }
        1
    }
    unsafe extern "C" fn yes(_: *const Plugin) -> Yes {
        1
    }
    /// By steps of 10, and not too small.
    unsafe extern "C" fn adjust(_: *const Plugin, w: *mut u32, h: *mut u32) -> Yes {
        unsafe {
            *w = (*w / 10 * 10).max(100);
            *h = (*h / 10 * 10).max(50);
        }
        1
    }
    unsafe extern "C" fn set_size(plugin: *const Plugin, w: u32, h: u32) -> Yes {
        let window = &unsafe { made(plugin) }.window;
        window.size.set([w as i32, h as i32]);
        window.panel.borrow().iter().for_each(|p| p.resize([w as i32, h as i32]));
        1
    }
    unsafe extern "C" fn set_parent(plugin: *const Plugin, parent: *const clap::Window) -> Yes {
        let toy = unsafe { made(plugin) };
        let panel = Panel::open(unsafe { (*parent).at } as isize, toy.window.size.get(), Rc::new(ClapBody(plugin)));
        let yes = panel.is_some();
        *toy.window.panel.borrow_mut() = panel;
        yes.into()
    }
    clap::PluginGui {
        is_api_supported: Some(can),
        get_preferred_api: None,
        create: Some(create),
        destroy: Some(destroy),
        set_scale: Some(scale),
        get_size: Some(size),
        can_resize: Some(yes),
        get_resize_hints: None,
        adjust_size: Some(adjust),
        set_size: Some(set_size),
        set_parent: Some(set_parent),
        set_transient: None,
        suggest_title: None,
        show: Some(yes),
        hide: Some(yes),
    }
};

/// The window, which goes before its plug-in.
struct ClapBody(*const clap::Plugin);

impl ClapBody {
    fn tell(&self, told: Told) {
        let toy = unsafe { made(self.0) };
        if let Told::Value(id, value) = told {
            toy.values.set(id, value);
        }
        lock(&toy.told).push(told);
        if let Some(host) = self.host::<clap::HostParams>(clap::PARAMS) {
            host.request_flush.iter().for_each(|f| unsafe { f(toy.host) });
        }
    }

    fn host<T>(&self, id: &CStr) -> Option<&'static T> {
        unsafe {
            let host = made(self.0).host;
            (*host).get_extension.and_then(|f| f(host, id.as_ptr()).cast::<T>().as_ref())
        }
    }
}

impl Body for ClapBody {
    fn begin(&self) {
        self.tell(Told::Begin(GAIN));
    }

    fn moved(&self, to: f64) {
        self.tell(Told::Value(GAIN, plain(&KNOBS[0], to)));
    }

    fn end(&self) {
        self.tell(Told::End(GAIN));
    }

    fn hidden(&self) {
        let toy = unsafe { made(self.0) };
        toy.values.set(HIDDEN, 1.0 - toy.values.get(HIDDEN));
        if let Some(f) = self.host::<clap::HostChanged>(clap::STATE).and_then(|h| h.changed) {
            unsafe { f(toy.host) };
        }
    }

    fn preset(&self) {
        let toy = unsafe { made(self.0) };
        PRESET.iter().for_each(|(id, v)| assert!(toy.values.set(*id, *v)));
        if let Some(f) = self.host::<clap::HostParams>(clap::PARAMS).and_then(|h| h.rescan) {
            unsafe { f(toy.host, clap::RESCAN_VALUES) };
        }
    }

    fn grow(&self, [w, h]: [i32; 2]) {
        let toy = unsafe { made(self.0) };
        if let Some(f) = self.host::<clap::HostGui>(clap::GUI).and_then(|h| h.request_resize) {
            if unsafe { f(toy.host, w as u32, h as u32) } != 0 {
                toy.window.size.set([w, h]);
                toy.window.panel.borrow().iter().for_each(|p| p.resize([w, h]));
            }
        }
    }

    fn level(&self) -> f64 {
        normal(&KNOBS[0], unsafe { made(self.0) }.values.get(GAIN))
    }

    fn fall(&self) {
        fall();
    }
}

// ---- VST 3 --------------------------------------------------------------------------------------

/// The classes: each toy, then its half with the settings.
fn class(i: usize, settings: bool) -> Tuid {
    tuid(0x52555354, 0x59564547, settings.into(), i as u32)
}

/// What the half with the sound asks of the host.
struct Half {
    core: Mutex<Core>,
    i: usize,
}

type Sound = Ours<vst3::Component, std::sync::Arc<Half>>;
type Play = Ours<vst3::Processor, std::sync::Arc<Half>>;

/// The half with the settings: their values, from 0 to 1.
struct Desk {
    values: [f64; KNOBS.len()],
    /// Whom it tells that it has to be started again.
    host: *mut c_void,
    i: usize,
    /// Its window, while it is there: it shows the values.
    view: *mut c_void,
}

impl Toy {
    pub fn vst3_factory(self) -> *mut c_void {
        type Made = Ours<vst3::Factory, ()>;
        unsafe extern "system" fn count(_: *mut c_void) -> i32 {
            2 * ALL.len() as i32
        }
        unsafe extern "system" fn info(_: *mut c_void, _: *mut c_void) -> i32 {
            vst3::NOT_IMPLEMENTED
        }
        unsafe extern "system" fn one(_: *mut c_void, i: i32, to: *mut vst3::Class) -> i32 {
            let (i, to) = (i as usize, unsafe { &mut *to });
            to.id = class(i % ALL.len(), i >= ALL.len());
            write_text(&mut to.name, ALL[i % ALL.len()].2.to_bytes());
            write_text(&mut to.category, if i < ALL.len() { b"Audio Module Class" } else { b"Component Controller Class" });
            vst3::OK
        }
        unsafe extern "system" fn two(at: *mut c_void, i: i32, to: *mut vst3::Class2) -> i32 {
            unsafe {
                // It begins as the first version does.
                one(at, i, to.cast());
                let synth = ALL[i as usize % ALL.len()].0 == Does::Synth;
                write_text(&mut (*to).kinds, if synth { b"Instrument|Synth" } else { b"Fx|Dynamics" });
                write_text(&mut (*to).vendor, b"Rustyveg");
                write_text(&mut (*to).version, b"1.0");
            }
            vst3::OK
        }
        unsafe extern "system" fn three(_: *mut c_void, _: i32, _: *mut vst3::ClassW) -> i32 {
            vst3::NOT_IMPLEMENTED
        }
        unsafe extern "system" fn create(_: *mut c_void, id: *const Tuid, _: *const Tuid, to: *mut *mut c_void) -> i32 {
            for (i, (does, ..)) in ALL.iter().enumerate() {
                if unsafe { *id } == class(i, false) {
                    let half = Half { core: Mutex::new(Core::new(*does)), i };
                    unsafe { to.write(Sound::held(&COMPONENT, &[vst3::COMPONENT, vst3::PLUGIN_BASE], half.into()).give()) };
                    return vst3::OK;
                }
                if unsafe { *id } == class(i, true) {
                    let desk = Desk { values: std::array::from_fn(|k| normal(&KNOBS[k], 0.0)), host: std::ptr::null_mut(), i, view: std::ptr::null_mut() };
                    unsafe { to.write(Ours::held(&CONTROLLER, &[vst3::CONTROLLER, vst3::PLUGIN_BASE], Mutex::new(desk)).give()) };
                    return vst3::OK;
                }
            }
            vst3::NO_INTERFACE
        }
        static FACTORY: vst3::Factory =
            vst3::Factory { unknown: Made::UNKNOWN, factory_info: info, count, class: one, create, class_2: two, class_unicode: three, set_host: ok_with };
        Ours::held(&FACTORY, &[vst3::FACTORY, vst3::FACTORY_2], ()).give()
    }
}

fn normal(k: &Knob, value: f64) -> f64 {
    (value - k.min) / (k.max - k.min)
}

fn plain(k: &Knob, normal: f64) -> f64 {
    let value = k.min + normal * (k.max - k.min);
    if k.steps > 0 { value.round() } else { value }
}

unsafe extern "system" fn ok(_: *mut c_void) -> i32 {
    vst3::OK
}

unsafe extern "system" fn ok_with(_: *mut c_void, _: *mut c_void) -> i32 {
    vst3::OK
}

/// All that a stream has.
unsafe fn read(from: *mut c_void) -> Vec<u8> {
    let (mut all, mut some, mut n) = (Vec::new(), [0u8; 9], 0);
    let f = unsafe { &**from.cast::<*const vst3::Stream>() };
    while unsafe { (f.read)(from, some.as_mut_ptr().cast(), 9, &mut n) } == vst3::OK && n > 0 {
        all.extend(&some[..n as usize]);
    }
    all
}

unsafe fn write(to: *mut c_void, bytes: &[u8]) -> i32 {
    let f = unsafe { &**to.cast::<*const vst3::Stream>() };
    unsafe { (f.write)(to, bytes.as_ptr().cast_mut().cast(), bytes.len() as i32, std::ptr::null_mut()) }
}

static COMPONENT: vst3::Component = {
    unsafe extern "system" fn query(at: *mut c_void, id: *const Tuid, to: *mut *mut c_void) -> i32 {
        unsafe {
            if *id == vst3::PROCESSOR {
                // Another object, on the same half.
                to.write(Play::held(&PROCESSOR, &[vst3::PROCESSOR], Sound::inside(at).clone()).give());
                return vst3::OK;
            }
            (Sound::UNKNOWN.query)(at, id, to)
        }
    }
    unsafe extern "system" fn settings(at: *mut c_void, to: *mut Tuid) -> i32 {
        unsafe { to.write(class(Sound::inside(at).i, true)) };
        vst3::OK
    }
    unsafe extern "system" fn mode(_: *mut c_void, _: i32) -> i32 {
        vst3::OK
    }
    unsafe extern "system" fn count(at: *mut c_void, media: i32, direction: i32) -> i32 {
        if media == vst3::AUDIO { lock(&unsafe { Sound::inside(at) }.core).sizes(direction == vst3::INPUT).len() as i32 } else { 0 }
    }
    unsafe extern "system" fn bus(at: *mut c_void, _: i32, direction: i32, i: i32, to: *mut vst3::BusInfo) -> i32 {
        let to = unsafe { &mut *to };
        to.channels = lock(&unsafe { Sound::inside(at) }.core).sizes(direction == vst3::INPUT)[i as usize] as i32;
        to.kind = i;
        vst3::OK
    }
    unsafe extern "system" fn route(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
        vst3::NOT_IMPLEMENTED
    }
    unsafe extern "system" fn activate_bus(_: *mut c_void, _: i32, _: i32, _: i32, _: u8) -> i32 {
        vst3::OK
    }
    unsafe extern "system" fn active(at: *mut c_void, yes: u8) -> i32 {
        if yes != 0 {
            lock(&unsafe { Sound::inside(at) }.core).start();
        }
        vst3::OK
    }
    unsafe extern "system" fn set_state(at: *mut c_void, from: *mut c_void) -> i32 {
        let bytes = unsafe { read(from) };
        if lock(&unsafe { Sound::inside(at) }.core).values.take(&bytes) { vst3::OK } else { vst3::FALSE }
    }
    unsafe extern "system" fn get_state(at: *mut c_void, to: *mut c_void) -> i32 {
        let bytes = lock(&unsafe { Sound::inside(at) }.core).values.bytes();
        unsafe { write(to, &bytes) }
    }
    vst3::Component {
        base: vst3::Base { unknown: vst3::Unknown { query, ..Sound::UNKNOWN }, initialize: ok_with, terminate: ok },
        controller_class: settings,
        set_io_mode: mode,
        bus_count: count,
        bus_info: bus,
        routing_info: route,
        activate_bus,
        set_active: active,
        set_state,
        get_state,
    }
};

static PROCESSOR: vst3::Processor = {
    unsafe extern "system" fn arrange(at: *mut c_void, _: *mut u64, _: i32, _: *mut u64, _: i32) -> i32 {
        // It is as it is.
        let _ = at;
        vst3::FALSE
    }
    unsafe extern "system" fn arranged(at: *mut c_void, direction: i32, i: i32, to: *mut u64) -> i32 {
        let size = lock(&unsafe { Play::inside(at) }.core).sizes(direction == vst3::INPUT)[i as usize];
        unsafe { to.write(if size == 1 { vst3::MONO } else { vst3::STEREO }) };
        vst3::OK
    }
    unsafe extern "system" fn can(_: *mut c_void, size: i32) -> i32 {
        if size == vst3::SAMPLE_32 { vst3::OK } else { vst3::FALSE }
    }
    unsafe extern "system" fn late(at: *mut c_void) -> u32 {
        lock(&unsafe { Play::inside(at) }.core).late as u32
    }
    unsafe extern "system" fn setup(at: *mut c_void, setup: *mut vst3::Setup) -> i32 {
        let (mut core, setup) = (lock(&unsafe { Play::inside(at) }.core), unsafe { &*setup });
        (core.rate, core.offline) = (setup.rate, setup.mode == vst3::OFFLINE);
        vst3::OK
    }
    unsafe extern "system" fn processing(_: *mut c_void, _: u8) -> i32 {
        vst3::NOT_IMPLEMENTED
    }
    unsafe extern "system" fn process(at: *mut c_void, data: *mut vst3::Data) -> i32 {
        unsafe {
            let (core, d) = (&mut *lock(&Play::inside(at).core), &*data);
            let channels = |b: *mut vst3::BusBuffers, n: i32| -> Vec<*mut f32> {
                (0..n as usize).flat_map(|i| (0..(*b.add(i)).channels as usize).map(move |c| *(*b.add(i)).buffers.add(c))).collect()
            };
            let t = &*d.context;
            let right = t.bar <= t.music && t.bar % f64::from(t.signature_num) == 0.0;
            core.music = [t.tempo, t.music, if right { t.signature_num.into() } else { -1.0 }];
            // Each value holds from its sample on.
            let mut moves = Vec::new();
            let list = d.in_changes;
            let f = &**list.cast::<*const vst3::Changes>();
            for i in 0..(f.count)(list) {
                let q = (f.queue)(list, i);
                let of = &**q.cast::<*const vst3::ValueQueue>();
                for k in 0..(of.count)(q) {
                    let (mut at, mut value) = (0, 0.0);
                    (of.point)(q, k, &mut at, &mut value);
                    moves.push((at, (of.param)(q), value));
                }
            }
            let (ins, outs) = (channels(d.inputs, d.inputs_count), channels(d.outputs, d.outputs_count));
            for i in 0..=d.frames {
                for (_, id, value) in moves.iter().filter(|m| m.0 == i) {
                    if let Some(k) = knob(*id) {
                        core.values.set(*id, plain(k, *value));
                    }
                }
                if i < d.frames {
                    core.play(&ins, &outs, i as usize, i as usize + 1);
                }
            }
        }
        vst3::OK
    }
    vst3::Processor { unknown: Play::UNKNOWN, set_arrangements: arrange, arrangement: arranged, can_process: can, latency: late, setup, set_processing: processing, process, tail: late }
};

static CONTROLLER: vst3::Controller = {
    type Made = Ours<vst3::Controller, Mutex<Desk>>;
    unsafe extern "system" fn count(_: *mut c_void) -> i32 {
        KNOBS.len() as i32
    }
    unsafe extern "system" fn info(_: *mut c_void, i: i32, to: *mut vst3::ParamInfo) -> i32 {
        let (k, to) = (&KNOBS[i as usize], unsafe { &mut *to });
        (to.id, to.steps, to.default) = (k.id, k.steps as i32, normal(k, 0.0));
        to.title = vst3::wide_to(&k.name.to_string_lossy());
        to.units = vst3::wide_to(if k.id == GAIN { "dB" } else { "" });
        to.flags = vst3::CAN_AUTOMATE | if k.hidden { vst3::HIDDEN } else { 0 };
        vst3::OK
    }
    unsafe extern "system" fn to_text(_: *mut c_void, id: u32, value: f64, to: *mut vst3::Text128) -> i32 {
        let Some(k) = knob(id) else { return vst3::INVALID };
        unsafe { to.write(vst3::wide_to(&k.text(plain(k, value)))) };
        vst3::OK
    }
    unsafe extern "system" fn from_text(_: *mut c_void, id: u32, text: *mut u16, to: *mut f64) -> i32 {
        let text = vst3::wide_in(unsafe { std::slice::from_raw_parts(text, 128) });
        let (Some(k), Ok(n)) = (knob(id), text.parse::<f64>()) else { return vst3::FALSE };
        unsafe { to.write(normal(k, n)) };
        vst3::OK
    }
    unsafe extern "system" fn plain_of(_: *mut c_void, id: u32, value: f64) -> f64 {
        knob(id).map_or(value, |k| plain(k, value))
    }
    unsafe extern "system" fn normal_of(_: *mut c_void, id: u32, value: f64) -> f64 {
        knob(id).map_or(value, |k| normal(k, value))
    }
    fn place(id: u32) -> Option<usize> {
        KNOBS.iter().position(|k| k.id == id)
    }
    unsafe extern "system" fn value(at: *mut c_void, id: u32) -> f64 {
        place(id).map_or(0.0, |i| lock(unsafe { Made::inside(at) }).values[i])
    }
    unsafe extern "system" fn set(at: *mut c_void, id: u32, value: f64) -> i32 {
        let Some(i) = place(id) else { return vst3::INVALID };
        let mut desk = lock(unsafe { Made::inside(at) });
        let (was, host, view) = (std::mem::replace(&mut desk.values[i], value), desk.host, desk.view);
        drop(desk);
        if !view.is_null() {
            unsafe { View::inside(view) }.panel.borrow().iter().for_each(|p| p.draw());
        }
        if id == AHEAD && was != value && !host.is_null() {
            unsafe { ((**host.cast::<*const vst3::Handler>()).restart)(host, vst3::LATENCY_CHANGED) };
        }
        vst3::OK
    }
    unsafe extern "system" fn told(at: *mut c_void, host: *mut c_void) -> i32 {
        lock(unsafe { Made::inside(at) }).host = host;
        vst3::OK
    }
    unsafe extern "system" fn view(at: *mut c_void, _: *const c_char) -> *mut c_void {
        let mut desk = lock(unsafe { Made::inside(at) });
        if ALL[desk.i].0 == Does::Side {
            return std::ptr::null_mut();
        }
        let window = Vst3Window { desk: at, frame: Cell::new(std::ptr::null_mut()), size: Cell::new(at_scale(1.0)), panel: RefCell::default() };
        desk.view = View::held(&VIEW, &[vst3::PLUG_VIEW], window).give();
        desk.view
    }
    /// Those of the other half: its own values are the same.
    unsafe extern "system" fn follow(at: *mut c_void, from: *mut c_void) -> i32 {
        let values = Values::default();
        if !values.take(&unsafe { read(from) }) {
            return vst3::FALSE;
        }
        lock(unsafe { Made::inside(at) }).values = std::array::from_fn(|i| normal(&KNOBS[i], values.get(KNOBS[i].id)));
        vst3::OK
    }
    vst3::Controller {
        base: vst3::Base { unknown: Made::UNKNOWN, initialize: ok_with, terminate: ok },
        set_component_state: follow,
        set_state: ok_with,
        get_state: ok_with,
        count,
        info,
        to_text,
        from_text,
        to_plain: plain_of,
        from_plain: normal_of,
        value,
        set_value: set,
        set_handler: told,
        create_view: view,
    }
};

/// Its window, which goes before the half with the settings.
struct Vst3Window {
    desk: *mut c_void,
    frame: Cell<*mut c_void>,
    size: Cell<[i32; 2]>,
    panel: RefCell<Option<Panel>>,
}

type View = Ours<vst3::PlugView, Vst3Window>;
type Scale = Ours<vst3::ContentScale, ViewAt>;

/// The other interface of a window, on the same one.
struct ViewAt(*mut c_void);

static VIEW: vst3::PlugView = {
    use vst3::ViewRect;
    unsafe extern "system" fn query(at: *mut c_void, id: *const Tuid, to: *mut *mut c_void) -> i32 {
        unsafe extern "system" fn scale(at: *mut c_void, scale: f32) -> i32 {
            let w = unsafe { View::inside(Scale::inside(at).0) };
            if unsafe { w.desk() }.does() == Does::Nonsense {
                return vst3::FALSE;
            }
            w.size.set(at_scale(scale.into()));
            vst3::OK
        }
        static SCALE: vst3::ContentScale = vst3::ContentScale { unknown: Scale::UNKNOWN, set_scale: scale };
        unsafe {
            if *id == vst3::CONTENT_SCALE {
                to.write(Scale::held(&SCALE, &[vst3::CONTENT_SCALE], ViewAt(at)).give());
                return vst3::OK;
            }
            (View::UNKNOWN.query)(at, id, to)
        }
    }
    unsafe extern "system" fn can(_: *mut c_void, place: *const c_char) -> i32 {
        if unsafe { CStr::from_ptr(place) } == vst3::HWND { vst3::OK } else { vst3::FALSE }
    }
    unsafe extern "system" fn attached(at: *mut c_void, parent: *mut c_void, _: *const c_char) -> i32 {
        let w = unsafe { View::inside(at) };
        *w.panel.borrow_mut() = Panel::open(parent as isize, w.size.get(), Rc::new(Vst3Body(at)));
        if w.panel.borrow().is_some() { vst3::OK } else { vst3::FALSE }
    }
    unsafe extern "system" fn removed(at: *mut c_void) -> i32 {
        let w = unsafe { View::inside(at) };
        drop(w.panel.take());
        unsafe { w.desk() }.0.view = std::ptr::null_mut();
        vst3::OK
    }
    unsafe extern "system" fn wheel(_: *mut c_void, _: f32) -> i32 {
        vst3::FALSE
    }
    unsafe extern "system" fn key(_: *mut c_void, _: u16, _: i16, _: i16) -> i32 {
        vst3::FALSE
    }
    unsafe extern "system" fn size(at: *mut c_void, to: *mut ViewRect) -> i32 {
        let [right, bottom] = unsafe { View::inside(at) }.size.get();
        unsafe { to.write(ViewRect { left: 0, top: 0, right, bottom }) };
        vst3::OK
    }
    unsafe extern "system" fn on_size(at: *mut c_void, to: *mut ViewRect) -> i32 {
        let (w, r) = unsafe { (View::inside(at), *to) };
        w.size.set([r.right - r.left, r.bottom - r.top]);
        w.panel.borrow().iter().for_each(|p| p.resize(w.size.get()));
        vst3::OK
    }
    unsafe extern "system" fn focus(_: *mut c_void, _: u8) -> i32 {
        vst3::OK
    }
    unsafe extern "system" fn frame(at: *mut c_void, frame: *mut c_void) -> i32 {
        unsafe { View::inside(at) }.frame.set(frame);
        vst3::OK
    }
    /// By steps of 10, and not too small.
    unsafe extern "system" fn check(_: *mut c_void, to: *mut ViewRect) -> i32 {
        let r = unsafe { &mut *to };
        r.right = r.left + ((r.right - r.left) / 10 * 10).max(100);
        r.bottom = r.top + ((r.bottom - r.top) / 10 * 10).max(50);
        vst3::OK
    }
    vst3::PlugView {
        unknown: vst3::Unknown { query, ..View::UNKNOWN },
        is_supported: can,
        attached,
        removed,
        on_wheel: wheel,
        on_key_down: key,
        on_key_up: key,
        size,
        on_size,
        on_focus: focus,
        set_frame: frame,
        can_resize: ok,
        check_size: check,
    }
};

/// The half with the settings, held for a moment.
struct AtDesk<'a>(std::sync::MutexGuard<'a, Desk>);

impl AtDesk<'_> {
    fn does(&self) -> Does {
        ALL[self.0.i].0
    }
}

impl Vst3Window {
    /// # Safety
    /// The half with the settings is still there.
    unsafe fn desk(&self) -> AtDesk<'_> {
        AtDesk(lock(unsafe { Ours::<vst3::Controller, Mutex<Desk>>::inside(self.desk) }))
    }
}

/// What is done in the window at this address.
struct Vst3Body(*mut c_void);

impl Vst3Body {
    fn window(&self) -> &Vst3Window {
        unsafe { View::inside(self.0) }
    }

    /// Something for the host.
    fn tell<R>(&self, f: impl FnOnce(&vst3::Handler, *mut c_void) -> R) {
        let host = unsafe { self.window().desk() }.0.host;
        if !host.is_null() {
            f(unsafe { &**host.cast::<*const vst3::Handler>() }, host);
        }
    }

    fn change(&self, id: u32, value: f64) {
        if let Some(i) = KNOBS.iter().position(|k| k.id == id) {
            unsafe { self.window().desk() }.0.values[i] = value;
        }
        self.tell(|f, host| unsafe { (f.perform_edit)(host, id, value) });
    }
}

impl Body for Vst3Body {
    fn begin(&self) {
        self.tell(|f, host| unsafe { (f.begin_edit)(host, GAIN) });
    }

    fn moved(&self, to: f64) {
        self.change(GAIN, to);
    }

    fn end(&self) {
        self.tell(|f, host| unsafe { (f.end_edit)(host, GAIN) });
    }

    fn hidden(&self) {
        let now = unsafe { self.window().desk() }.0.values[KNOBS.len() - 1];
        self.change(HIDDEN, 1.0 - now);
        self.tell(|f, host| unsafe {
            let mut more = std::ptr::null_mut();
            if (f.unknown.query)(host, &vst3::HANDLER_2, &mut more) == vst3::OK {
                let more = crate::com::Com::<vst3::Handler2>::own(more).unwrap();
                (more.f().set_dirty)(more.at(), 1);
            }
        });
    }

    fn preset(&self) {
        for (id, value) in PRESET {
            self.change(id, knob(id).map_or(0.0, |k| normal(k, value)));
        }
        self.tell(|f, host| unsafe { (f.restart)(host, vst3::VALUES_CHANGED) });
    }

    fn grow(&self, [right, bottom]: [i32; 2]) {
        let frame = self.window().frame.get();
        if !frame.is_null() {
            unsafe { ((**frame.cast::<*const vst3::PlugFrame>()).resize_view)(frame, self.0, &mut vst3::ViewRect { left: 0, top: 0, right, bottom }) };
        }
    }

    fn level(&self) -> f64 {
        unsafe { self.window().desk() }.0.values[0]
    }

    fn fall(&self) {
        fall();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::{Library, Plugin};
    use crate::wire;

    /// Its values make it late: it asks to be started again, and it is, once, before the first sound. Later, it
    /// would lose what it heard.
    #[test]
    fn values_given_before_the_start_do_not_start_it_again() {
        let path = Path::new("toy");
        let libraries: [Box<dyn Library>; 2] = [Box::new(crate::clap_host::Library::open(path, Some(Toy(()))).unwrap()), Box::new(crate::vst3_host::Library::open(path, Some(Toy(()))).unwrap())];
        for library in libraries {
            let card = library.list().into_iter().find(|c| c.name == "Toy Gain").unwrap();
            let mut toy: Box<dyn Plugin> = library.create(&card.key).unwrap();
            toy.channels().unwrap();
            let ahead = toy.describe().settings.into_iter().find(|s| s.name == "Look ahead").unwrap();
            let sound = wire::Sound { rate: 48_000, channels: 2, live: false };
            let half = ahead.min + (ahead.max - ahead.min) / 2.0;
            let mut player = toy.start(sound, None, &[(ahead.id, half)]).unwrap();
            assert_eq!(player.late(), 1024);
            assert!(!toy.tend());
            player.pause();
        }
    }
}
