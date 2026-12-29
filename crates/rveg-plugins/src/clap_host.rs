//! A host of CLAP plug-ins ([`crate::clap`]).

use std::ffi::{CStr, CString, c_char, c_void};
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use rveg_audio::fx::Pulse;

use crate::clap::*;
use crate::hands::Hands;
use crate::serve::{self, Player, State, lock, without_tiny_numbers};
use crate::toy::Toy;
use crate::window::{self, Face, NO_WINDOW};
use crate::wire::{Block, Card, Change, MOST_KEPT, Setting, Sound};
use crate::wiring::{MOST, Side, give, take};

pub struct Library {
    factory: *const Factory,
}

impl Library {
    pub fn open(path: &Path, toy: Option<Toy>) -> Result<Library, String> {
        let entry: *const Entry = match toy {
            Some(toy) => toy.clap_entry(),
            None => {
                #[cfg(windows)]
                let found = {
                    let library = rveg_core::program::Library::of_others(path).map_err(|e| e.to_string())?;
                    library.function(c"clap_entry").ok_or("it has no plug-in in it")?.cast_const().cast()
                };
                #[cfg(not(windows))]
                let found = return Err("not on this system yet".into());
                found
            }
        };
        let at = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: the variable that every library of this kind has, of this shape since its first version.
        let factory = unsafe {
            let entry = &*entry;
            if entry.version.major != VERSION.major {
                return Err(format!("version {} of CLAP", entry.version.major));
            }
            if !entry.init.is_some_and(|f| f(at.as_ptr()) != 0) {
                return Err("its library did not start".into());
            }
            entry.get_factory.map_or(std::ptr::null(), |f| f(FACTORY.as_ptr())).cast::<Factory>()
        };
        if factory.is_null() { Err("it has no plug-in in it".into()) } else { Ok(Library { factory }) }
    }
}

/// # Safety
/// `d` is a descriptor of a loaded library.
unsafe fn card(d: *const Descriptor) -> Option<Card> {
    unsafe {
        let d = d.as_ref()?;
        let mut kinds = Vec::new();
        for i in 0..64 {
            match d.features.is_null() || (*d.features.add(i)).is_null() {
                true => break,
                false => kinds.push(text(*d.features.add(i))),
            }
        }
        Some(Card { key: text(d.id), name: text(d.name), vendor: text(d.vendor), version: text(d.plugin_version), kinds, ..Card::default() })
    }
}

impl serve::Library for Library {
    fn list(&self) -> Vec<Card> {
        // SAFETY: the factory of a loaded library, on the first thread.
        unsafe {
            let (Some(count), Some(get)) = ((*self.factory).count, (*self.factory).descriptor) else { return Vec::new() };
            (0..count(self.factory)).filter_map(|i| card(get(self.factory, i))).filter(|c| !c.key.is_empty()).collect()
        }
    }

    fn create(&self, key: &str) -> Result<Box<dyn serve::Plugin>, String> {
        Ok(Box::new(Plugin::new(self.factory, key)?))
    }
}

/// What the plug-in may ask of us, from any thread.
struct Asked {
    first: ThreadId,
    /// The thread of its sound, while it plays.
    playing: Mutex<Option<ThreadId>>,
    restart: AtomicBool,
    callback: AtomicBool,
    timers: Mutex<Vec<Timer>>,
    next_timer: AtomicU32,
    /// It has values to tell, and no sound to tell them with.
    flush: AtomicBool,
    hands: Arc<Hands>,
    /// The frame of its window, while it is open.
    frame: AtomicIsize,
    /// The size that it asked for from another thread.
    size: Mutex<Option<[i32; 2]>>,
    /// It closed its window, or asks for it.
    gone: AtomicBool,
}

struct Timer {
    id: u32,
    every: Duration,
    due: Instant,
}

/// The one a host pointer belongs to.
///
/// # Safety
/// `host` was made by [`Plugin::new`].
unsafe fn asked<'a>(host: *const Host) -> &'a Asked {
    unsafe { &*(*host).data.cast::<Asked>() }
}

unsafe extern "C" fn host_extension(_: *const Host, id: *const c_char) -> *const c_void {
    unsafe extern "C" fn nothing(_: *const Host) {}
    unsafe extern "C" fn rescan(host: *const Host, what: u32) {
        if what & RESCAN_VALUES != 0 {
            unsafe { asked(host) }.hands.dirty();
        }
    }
    unsafe extern "C" fn dirty(host: *const Host) {
        unsafe { asked(host) }.hands.dirty();
    }
    unsafe extern "C" fn flush(host: *const Host) {
        unsafe { asked(host) }.flush.store(true, Ordering::Release);
    }
    unsafe extern "C" fn resize(host: *const Host, w: u32, h: u32) -> Yes {
        let asked = unsafe { asked(host) };
        let (frame, size) = (asked.frame.load(Ordering::Acquire), [w.min(1 << 20) as i32, h.min(1 << 20) as i32]);
        if asked.first == std::thread::current().id() {
            // Before it is in the frame, its size will be asked for.
            return (frame == 0 || window::resize(frame, size)).into();
        }
        *lock(&asked.size) = Some(size);
        1
    }
    unsafe extern "C" fn show(host: *const Host) -> Yes {
        (unsafe { asked(host) }.frame.load(Ordering::Acquire) != 0).into()
    }
    unsafe extern "C" fn hide(host: *const Host) -> Yes {
        unsafe { asked(host) }.gone.store(true, Ordering::Release);
        1
    }
    unsafe extern "C" fn closed(host: *const Host, _: Yes) {
        unsafe { asked(host) }.gone.store(true, Ordering::Release);
    }
    unsafe extern "C" fn ports_changed(_: *const Host, _: u32) {}
    unsafe extern "C" fn clear(_: *const Host, _: u32, _: u32) {}
    unsafe extern "C" fn no(_: *const Host, _: u32) -> Yes {
        0
    }
    unsafe extern "C" fn restart(host: *const Host) {
        unsafe { asked(host) }.restart.store(true, Ordering::Release);
    }
    unsafe extern "C" fn is_first(host: *const Host) -> Yes {
        (unsafe { asked(host) }.first == std::thread::current().id()).into()
    }
    unsafe extern "C" fn is_playing(host: *const Host) -> Yes {
        (*lock(&unsafe { asked(host) }.playing) == Some(std::thread::current().id())).into()
    }
    unsafe extern "C" fn log(_: *const Host, severity: i32, words: *const c_char) {
        // Warnings and above.
        if severity >= 2 {
            eprintln!("{}", unsafe { text(words) });
        }
    }
    unsafe extern "C" fn register(host: *const Host, ms: u32, id: *mut u32) -> Yes {
        let (asked, every) = (unsafe { asked(host) }, Duration::from_millis(ms.max(10).into()));
        let number = asked.next_timer.fetch_add(1, Ordering::Relaxed);
        lock(&asked.timers).push(Timer { id: number, every, due: Instant::now() + every });
        unsafe { id.write(number) };
        1
    }
    unsafe extern "C" fn unregister(host: *const Host, id: u32) -> Yes {
        lock(&unsafe { asked(host) }.timers).retain(|t| t.id != id);
        1
    }
    static PARAMS_OF_HOST: HostParams = HostParams { rescan: Some(rescan), clear: Some(clear), request_flush: Some(flush) };
    static PORTS: HostPorts = HostPorts { is_rescan_supported: Some(no), rescan: Some(ports_changed) };
    static LATE: HostChanged = HostChanged { changed: Some(restart) };
    static TAILS: HostChanged = HostChanged { changed: Some(nothing) };
    static STATES: HostChanged = HostChanged { changed: Some(dirty) };
    static WINDOWS: HostGui = HostGui { resize_hints_changed: Some(nothing), request_resize: Some(resize), request_show: Some(show), request_hide: Some(hide), closed: Some(closed) };
    static THREADS: HostThreads = HostThreads { is_main: Some(is_first), is_audio: Some(is_playing) };
    static LOGS: HostLog = HostLog { log: Some(log) };
    static TIMERS: HostTimer = HostTimer { register: Some(register), unregister: Some(unregister) };
    fn at<T>(x: &'static T) -> *const c_void {
        std::ptr::from_ref(x).cast()
    }
    if id.is_null() {
        return std::ptr::null();
    }
    let id = unsafe { CStr::from_ptr(id) };
    match id {
        _ if id == PARAMS => at(&PARAMS_OF_HOST),
        _ if id == AUDIO_PORTS => at(&PORTS),
        _ if id == LATENCY => at(&LATE),
        _ if id == STATE => at(&STATES),
        _ if id == TAIL => at(&TAILS),
        _ if id == GUI => at(&WINDOWS),
        _ if id == THREAD_CHECK => at(&THREADS),
        _ if id == LOG => at(&LOGS),
        _ if id == TIMER => at(&TIMERS),
        _ => std::ptr::null(),
    }
}

unsafe extern "C" fn request_restart(host: *const Host) {
    unsafe { asked(host) }.restart.store(true, Ordering::Release);
}

unsafe extern "C" fn request_process(_: *const Host) {}

unsafe extern "C" fn request_callback(host: *const Host) {
    unsafe { asked(host) }.callback.store(true, Ordering::Release);
}

/// The addresses that go to the thread of the sound.
#[derive(Clone, Copy)]
struct At(*const crate::clap::Plugin);

// SAFETY: CLAP says which functions are for which thread, and each of the two only calls its own.
unsafe impl Send for At {}

pub struct Plugin {
    at: At,
    asked: Arc<Asked>,
    /// What the plug-in knows of us, which must not move.
    _host: Box<Host>,
    params: *const PluginParams,
    sizes: Option<[(Vec<usize>, usize); 2]>,
    rate: Option<f64>,
    active: bool,
    state: Arc<State>,
    _key: CString,
}

/// Calls a function of the plug-in that may not be there.
macro_rules! call {
    ($plugin:expr, $f:ident $(, $a:expr)*) => {
        (*$plugin.0).$f.map(|f| f($plugin.0 $(, $a)*))
    };
}

impl Plugin {
    fn new(factory: *const Factory, key: &str) -> Result<Plugin, String> {
        let asked = Arc::new(Asked {
            first: std::thread::current().id(),
            playing: Mutex::new(None),
            restart: AtomicBool::new(false),
            callback: AtomicBool::new(false),
            timers: Mutex::default(),
            next_timer: AtomicU32::new(0),
            flush: AtomicBool::new(false),
            hands: Arc::default(),
            frame: AtomicIsize::new(0),
            size: Mutex::default(),
            gone: AtomicBool::new(false),
        });
        let host = Box::new(Host {
            version: VERSION,
            data: Arc::as_ptr(&asked).cast_mut().cast(),
            name: c"Rustyveg".as_ptr(),
            vendor: c"Rustyveg".as_ptr(),
            url: c"".as_ptr(),
            host_version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
            get_extension: Some(host_extension),
            request_restart: Some(request_restart),
            request_process: Some(request_process),
            request_callback: Some(request_callback),
        });
        let key = CString::new(key).map_err(|e| e.to_string())?;
        // SAFETY: on the first thread, a plug-in just made is started before anything else is asked of it.
        unsafe {
            let made = (*factory).create.map_or(std::ptr::null(), |f| f(factory, &*host, key.as_ptr()));
            if made.is_null() {
                return Err("it could not be made".into());
            }
            let at = At(made);
            // Dropped from here on, it is destroyed.
            let mut plugin = Plugin { at, asked, _host: host, params: std::ptr::null(), sizes: None, rate: None, active: false, state: Arc::default(), _key: key };
            if !call!(at, init).is_some_and(|yes| yes != 0) {
                return Err("it did not start".into());
            }
            plugin.params = plugin.extension(PARAMS);
            Ok(plugin)
        }
    }

    fn extension<T>(&self, id: &CStr) -> *const T {
        // SAFETY: on the first thread, once started; its shape is that of its name.
        unsafe { call!(self.at, get_extension, id.as_ptr()) }.unwrap_or(std::ptr::null()).cast()
    }

    /// Its settings, as it tells them.
    fn infos(&self) -> impl Iterator<Item = Box<ParamInfo>> + '_ {
        let (at, params) = (self.at.0, self.params);
        // SAFETY: on the first thread; a place for all of what it writes, where zeros are a value.
        let count = unsafe { params.as_ref().and_then(|p| p.count).map_or(0, |f| f(at)) };
        (0..count.min(100_000)).filter_map(move |i| unsafe {
            let mut info: Box<ParamInfo> = Box::new(std::mem::zeroed());
            ((*params).info?(at, i, &mut *info) != 0).then_some(info)
        })
    }

    /// Its settings that are for people.
    fn open_infos(&self) -> impl Iterator<Item = Box<ParamInfo>> + '_ {
        self.infos().filter(|i| i.flags & (HIDDEN | READ_ONLY | BYPASS) == 0)
    }

    /// Whether it has a window for a frame of ours, or one of its own (`true`). `None`: it has none.
    fn floats(&self) -> Option<bool> {
        let gui: *const PluginGui = self.extension(GUI);
        // SAFETY: on the first thread; a word that stays.
        let can = |floats: bool| unsafe { gui.as_ref().and_then(|g| g.is_api_supported).is_some_and(|f| f(self.at.0, WIN32.as_ptr(), floats.into()) != 0) };
        [false, true].into_iter().find(|floats| can(*floats))
    }

    /// The sizes of its inputs and of its outputs, and which ones are the main ones.
    fn ports(&self) -> Result<[(Vec<usize>, usize); 2], String> {
        let ports: *const PluginPorts = self.extension(AUDIO_PORTS);
        let mut sides = [(Vec::new(), 0), (Vec::new(), 0)];
        // SAFETY: on the first thread; a place for all of what it writes, where zeros are a value.
        unsafe {
            let Some(PluginPorts { count: Some(count), get: Some(get) }) = ports.as_ref() else { return Err("not an effect: it has no sound".into()) };
            for (side, input) in sides.iter_mut().zip([1, 0]) {
                for i in 0..count(self.at.0, input).min(64) {
                    let mut info: Box<PortInfo> = Box::new(std::mem::zeroed());
                    if get(self.at.0, i, input, &mut *info) == 0 {
                        return Err("it does not say what sound it takes".into());
                    }
                    if info.flags & MAIN_PORT != 0 {
                        side.1 = i as usize;
                    }
                    side.0.push(info.channels as usize);
                }
            }
        }
        Ok(sides)
    }

    fn activate(&mut self) -> Result<(), String> {
        let rate = self.rate.ok_or("it was not started")?;
        // SAFETY: on the first thread, nothing playing.
        unsafe {
            if !call!(self.at, activate, rate, 1, MOST as u32).is_some_and(|yes| yes != 0) {
                return Err("it did not start for this sound".into());
            }
            self.active = true;
            let latency: *const PluginLatency = self.extension(LATENCY);
            self.state.late.store(latency.as_ref().and_then(|l| l.get).map_or(0, |f| f(self.at.0)), Ordering::Release);
        }
        // What it asked for until now is done, its values given before the start may have made it ask: again
        // in the middle of the sound, it would lose what it heard.
        if self.asked.restart.swap(false, Ordering::AcqRel) && self.sizes.is_some() && self.ports().ok() != self.sizes {
            return Err("it changed its channels".into());
        }
        Ok(())
    }

    fn deactivate(&mut self) {
        if std::mem::take(&mut self.active) {
            // SAFETY: on the first thread, active, its player paused or gone.
            unsafe { call!(self.at, deactivate) };
        }
    }
}

impl serve::Plugin for Plugin {
    fn describe(&self) -> Card {
        // SAFETY: a plug-in keeps its descriptor.
        let mut card = unsafe { card((*self.at.0).descriptor) }.unwrap_or_default();
        for i in self.open_infos() {
            let mut value = i.default;
            // What it is worth when nothing is said is what counts, and is not always what it announces.
            // SAFETY: on the first thread; room for a number.
            unsafe { (*self.params).value.map(|f| f(self.at.0, i.id, &mut value)) };
            let steps = if i.flags & STEPPED != 0 { (i.max - i.min).clamp(0.0, u32::MAX as f64) as u32 } else { 0 };
            card.settings.push(Setting {
                id: i.id,
                name: text_in(&i.name),
                group: text_in(&i.module).trim_matches('/').to_owned(),
                unit: String::new(),
                min: i.min,
                max: i.max,
                default: value,
                steps,
                choices: Vec::new(),
            });
        }
        card.window = self.floats().is_some();
        card
    }

    fn text(&self, setting: u32, value: f64) -> Option<String> {
        let mut room = [0 as c_char; 256];
        // SAFETY: on the first thread; room for as many letters as announced, the last one a zero.
        let yes = unsafe { self.params.as_ref()?.to_text?(self.at.0, setting, value, room.as_mut_ptr(), 255) };
        (yes != 0).then(|| text_in(&room))
    }

    fn value(&self, setting: u32, text: &str) -> Option<f64> {
        let (text, mut value) = (CString::new(text).ok()?, 0.0);
        // SAFETY: on the first thread; a text with its zero, and room for a number.
        let yes = unsafe { self.params.as_ref()?.from_text?(self.at.0, setting, text.as_ptr(), &mut value) };
        (yes != 0 && value.is_finite()).then_some(value)
    }

    fn channels(&mut self) -> Result<(usize, usize), String> {
        let [ins, outs] = self.ports()?;
        // It says so when it cannot do anything with a sound.
        Side::new(ins.0.clone(), ins.1)?;
        Side::new(outs.0.clone(), outs.1)?;
        let sizes = (ins.0[ins.1], outs.0[outs.1]);
        self.sizes = Some([ins, outs]);
        Ok(sizes)
    }

    fn start(&mut self, sound: Sound, only: Option<usize>, values: &[(u32, f64)]) -> Result<Box<dyn Player>, String> {
        let [ins, outs] = self.sizes.clone().ok_or("it has no sound")?;
        // The voice before this one left it as it was.
        self.deactivate();
        self.state.broken.store(false, Ordering::Release);
        self.rate = Some(sound.rate.into());
        // Its values before its start: it must not go from its own to these at the first moment.
        let events: Vec<ParamValue> = values.iter().map(|&(setting, value)| event(&Change { at: 0, setting, value })).collect();
        // SAFETY: on the first thread, while it is not active.
        unsafe {
            if let Some(flush) = self.params.as_ref().and_then(|p| p.flush) {
                flush(self.at.0, &in_events(&events), &out_events(&self.asked.hands));
            }
            // An export is worth more work than what is heard as it goes. Those that do the same always have
            // nothing to say here.
            let render: *const PluginRender = self.extension(RENDER);
            if let Some(set) = render.as_ref().and_then(|r| r.set) {
                set(self.at.0, if sound.live { RENDER_REALTIME } else { RENDER_OFFLINE });
            }
        }
        self.activate()?;
        let buffers = |side: &Side| side.sizes.iter().map(|_| Buffer { data32: std::ptr::null_mut(), data64: std::ptr::null_mut(), channels: 0, latency: 0, constant_mask: 0 }).collect();
        let (ins, outs) = (Side::new(ins.0, ins.1)?, Side::new(outs.0, outs.1)?);
        Ok(Box::new(ClapPlayer {
            at: self.at,
            params: self.params,
            asked: self.asked.clone(),
            state: self.state.clone(),
            buffers: (buffers(&ins), buffers(&outs)),
            ins,
            outs,
            only,
            rate: sound.rate.into(),
            started: false,
            steady: 0,
            events: Vec::new(),
        }))
    }

    fn renew(&mut self) -> Result<(), String> {
        self.deactivate();
        // It may have asked because its inputs or outputs are others: its rooms no longer fit.
        if self.sizes.is_some() && self.ports().ok() != self.sizes {
            self.state.broken.store(true, Ordering::Release);
            return Err("it changed its channels".into());
        }
        self.activate().inspect_err(|_| self.state.broken.store(true, Ordering::Release))
    }

    fn tend(&mut self) -> bool {
        self.asked.restart.swap(false, Ordering::AcqRel) && self.rate.is_some()
    }

    fn chores(&self) -> Option<Box<dyn FnOnce()>> {
        let now = Instant::now();
        let due: Vec<u32> = lock(&self.asked.timers).iter_mut().filter(|t| t.due <= now).map(|t| {
            t.due = now + t.every;
            t.id
        }).collect();
        let (called, size) = (self.asked.callback.swap(false, Ordering::AcqRel), lock(&self.asked.size).take());
        if due.is_empty() && !called && size.is_none() {
            return None;
        }
        let (at, timers, frame) = (self.at, self.extension::<PluginTimer>(TIMER), self.asked.frame.load(Ordering::Acquire));
        Some(Box::new(move || {
            // SAFETY: on the first thread, the plug-in still there. A timer may take itself away, or add
            // another: the list is free meanwhile.
            unsafe {
                if called {
                    call!(at, on_main_thread);
                }
                if let Some(ring) = timers.as_ref().and_then(|t| t.on_timer) {
                    due.iter().for_each(|id| ring(at.0, *id));
                }
            }
            if let Some(size) = size.filter(|_| frame != 0) {
                window::resize(frame, size);
            }
        }))
    }

    fn rest(&self) -> Duration {
        // What it asks from another thread is seen soon enough.
        let most = Duration::from_millis(50);
        lock(&self.asked.timers).iter().map(|t| t.due.saturating_duration_since(Instant::now())).min().unwrap_or(most).min(most)
    }

    fn hands(&self) -> &Arc<Hands> {
        &self.asked.hands
    }

    fn values(&self) -> Vec<(u32, f64)> {
        // SAFETY: on the first thread.
        let Some(ask) = (unsafe { self.params.as_ref() }).and_then(|p| p.value) else { return Vec::new() };
        self.open_infos().filter_map(|i| {
            let mut value = i.default;
            // SAFETY: the same; room for a number.
            (unsafe { ask(self.at.0, i.id, &mut value) } != 0 && value.is_finite()).then_some((i.id, value))
        }).collect()
    }

    fn save(&self) -> Option<Vec<u8>> {
        unsafe extern "C" fn write(to: *const OutStream, from: *const c_void, n: u64) -> i64 {
            // SAFETY: the room of the call below, for as long as it lasts; as many bytes as announced.
            unsafe {
                let room = &mut *(*to).data.cast::<Vec<u8>>();
                // Beyond what a project may keep, one byte more is enough to know.
                if n > (2 * MOST_KEPT) as u64 || room.len() > MOST_KEPT {
                    return -1;
                }
                room.extend_from_slice(std::slice::from_raw_parts(from.cast::<u8>(), n as usize));
            }
            n as i64
        }
        let mut room: Vec<u8> = Vec::new();
        let to = OutStream { data: (&raw mut room).cast(), write: Some(write) };
        // SAFETY: on the first thread.
        let yes = unsafe { self.extension::<PluginState>(STATE).as_ref()?.save?(self.at.0, &to) };
        (yes != 0 || room.len() > MOST_KEPT).then_some(room)
    }

    fn load(&mut self, state: &[u8]) -> Result<(), String> {
        unsafe extern "C" fn read(from: *const InStream, to: *mut c_void, n: u64) -> i64 {
            // SAFETY: what is left of the call below, for as long as it lasts; as much room as announced.
            unsafe {
                let left = &mut *(*from).data.cast::<&[u8]>();
                let n = left.len().min(n as usize);
                std::ptr::copy_nonoverlapping(left.as_ptr(), to.cast(), n);
                *left = &left[n..];
                n as i64
            }
        }
        let mut left = state;
        let from = InStream { data: (&raw mut left).cast(), read: Some(read) };
        // SAFETY: on the first thread.
        let yes = unsafe { self.extension::<PluginState>(STATE).as_ref().and_then(|s| s.load).map(|f| f(self.at.0, &from)) };
        match yes {
            Some(yes) if yes != 0 => Ok(()),
            _ => Err("it does not take back what it gave to keep".into()),
        }
    }

    fn face(&self) -> Result<Rc<dyn Face>, String> {
        let gui: *const PluginGui = self.extension(GUI);
        let floats = self.floats().ok_or(NO_WINDOW)?;
        self.asked.gone.store(false, Ordering::Release);
        let face = ClapFace { at: self.at, gui, asked: self.asked.clone(), floats, made: Cell::new(false) };
        // SAFETY: on the first thread, once.
        if unsafe { (*gui).create.is_none_or(|f| f(self.at.0, WIN32.as_ptr(), floats.into()) == 0) } {
            return Err("it could not make its window".into());
        }
        face.made.set(true);
        Ok(Rc::new(face))
    }
}

/// Its window, from its making to its end.
struct ClapFace {
    at: At,
    gui: *const PluginGui,
    asked: Arc<Asked>,
    floats: bool,
    made: Cell<bool>,
}

/// Calls a function of the window that may not be there. All of them are for the first thread, which has the
/// only one of these objects.
macro_rules! gui {
    ($face:expr, $f:ident $(, $a:expr)*) => {
        // SAFETY: on the first thread, the window made and not yet destroyed, the plug-in behind it there.
        unsafe { (*$face.gui).$f.filter(|_| $face.made.get()).map(|f| f($face.at.0 $(, $a)*)) }
    };
}

impl Face for ClapFace {
    fn floats(&self) -> bool {
        self.floats
    }

    fn scale(&self, scale: f64) -> bool {
        gui!(self, set_scale, scale).is_some_and(|yes| yes != 0)
    }

    fn size(&self) -> Option<[i32; 2]> {
        let (mut w, mut h) = (0, 0);
        let yes = gui!(self, get_size, &mut w, &mut h)?;
        (yes != 0 && w > 0 && h > 0).then_some([w.min(1 << 20) as i32, h.min(1 << 20) as i32])
    }

    fn can_resize(&self) -> bool {
        gui!(self, can_resize).is_some_and(|yes| yes != 0)
    }

    fn fit(&self, [w, h]: [i32; 2]) -> [i32; 2] {
        let (mut fw, mut fh) = (w.max(1) as u32, h.max(1) as u32);
        match gui!(self, adjust_size, &mut fw, &mut fh) {
            Some(yes) if yes != 0 && fw > 0 && fh > 0 => [fw.min(1 << 20) as i32, fh.min(1 << 20) as i32],
            _ => [w, h],
        }
    }

    fn resize(&self, [w, h]: [i32; 2]) {
        gui!(self, set_size, w.max(1) as u32, h.max(1) as u32);
    }

    fn attach(&self, window: isize, title: &str) -> Result<(), String> {
        let place = Window { api: WIN32.as_ptr(), at: window as *mut c_void };
        if self.floats {
            gui!(self, set_transient, &place);
            if let Ok(title) = CString::new(title) {
                gui!(self, suggest_title, title.as_ptr());
            }
        } else {
            self.asked.frame.store(window, Ordering::Release);
            if gui!(self, set_parent, &place).is_none_or(|yes| yes == 0) {
                return Err("it could not make its window".into());
            }
        }
        // Some say no, and are there all the same.
        gui!(self, show);
        Ok(())
    }

    fn detach(&self) {
        self.asked.frame.store(0, Ordering::Release);
        gui!(self, hide);
        gui!(self, destroy);
        self.made.set(false);
    }

    fn is_gone(&self) -> bool {
        self.asked.gone.load(Ordering::Acquire)
    }
}

impl Drop for ClapFace {
    fn drop(&mut self) {
        if self.made.get() {
            self.detach();
        }
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.deactivate();
        // SAFETY: on the first thread, for the last time.
        unsafe { call!(self.at, destroy) };
    }
}

fn event(c: &Change) -> ParamValue {
    ParamValue {
        header: EventHeader { size: size_of::<ParamValue>() as u32, time: c.at, space: 0, kind: EVENT_PARAM_VALUE, flags: 0 },
        param: c.setting,
        // It finds the setting by its number.
        cookie: std::ptr::null_mut(),
        note: -1,
        port: -1,
        channel: -1,
        key: -1,
        value: c.value,
    }
}

/// The list of the events, as the plug-in reads it.
fn in_events(events: &Vec<ParamValue>) -> InEvents {
    unsafe extern "C" fn size(list: *const InEvents) -> u32 {
        unsafe { (*(*list).data.cast::<Vec<ParamValue>>()).len() as u32 }
    }
    unsafe extern "C" fn get(list: *const InEvents, i: u32) -> *const EventHeader {
        let events = unsafe { &*(*list).data.cast::<Vec<ParamValue>>() };
        events.get(i as usize).map_or(std::ptr::null(), |e| &raw const e.header)
    }
    InEvents { data: std::ptr::from_ref(events).cast_mut().cast(), size: Some(size), get: Some(get) }
}

/// What the plug-in says while it plays: what is done in its window.
fn out_events(hands: &Hands) -> OutEvents {
    unsafe extern "C" fn push(list: *const OutEvents, e: *const EventHeader) -> Yes {
        // SAFETY: the hands of the plug-in, there as long as it plays; an event has the shape of its kind, and
        // says how large it is.
        unsafe {
            let hands = &*(*list).data.cast::<Hands>();
            match e.as_ref().filter(|h| h.space == 0).map(|h| (h.kind, h.size as usize)) {
                Some((EVENT_PARAM_VALUE, n)) if n >= size_of::<ParamValue>() => {
                    let v = &*e.cast::<ParamValue>();
                    // Not that of a single note.
                    if v.key < 0 && v.note < 0 {
                        hands.value(v.param, v.value);
                    }
                }
                Some((EVENT_GESTURE_BEGIN, n)) if n >= size_of::<Gesture>() => hands.begin((*e.cast::<Gesture>()).param),
                Some((EVENT_GESTURE_END, n)) if n >= size_of::<Gesture>() => hands.end((*e.cast::<Gesture>()).param),
                _ => {}
            }
        }
        1
    }
    OutEvents { data: std::ptr::from_ref(hands).cast_mut().cast(), try_push: Some(push) }
}

struct ClapPlayer {
    at: At,
    params: *const PluginParams,
    asked: Arc<Asked>,
    state: Arc<State>,
    ins: Side,
    outs: Side,
    buffers: (Vec<Buffer>, Vec<Buffer>),
    only: Option<usize>,
    rate: f64,
    started: bool,
    steady: i64,
    events: Vec<ParamValue>,
}

// SAFETY: its pointers are to its own rooms, and to the plug-in ([`At`]).
unsafe impl Send for ClapPlayer {}

impl Player for ClapPlayer {
    fn play(&mut self, block: &mut Block, changes: &[Change], at: usize, n: usize) -> Result<(), String> {
        self.state.check()?;
        if !self.started {
            *lock(&self.asked.playing) = Some(std::thread::current().id());
            // SAFETY: on the thread of the sound, the plug-in active.
            self.started = unsafe { call!(self.at, start_processing) }.is_some_and(|yes| yes != 0);
            if !self.started {
                return Err("it did not start to play".into());
            }
        }
        self.events.clear();
        let here = |c: &&Change| (at..at + n).contains(&(c.at as usize));
        self.events.extend(changes.iter().filter(here).map(|c| event(&Change { at: c.at - at as u32, ..*c })));
        self.ins.silence();
        give(&block.sound, at, n, self.only, &mut self.ins);
        for (side, buffers) in [(&mut self.ins, &mut self.buffers.0), (&mut self.outs, &mut self.buffers.1)] {
            for ((channels, places), b) in side.ports().zip(buffers) {
                *b = Buffer { data32: places, data64: std::ptr::null_mut(), channels: channels as u32, latency: 0, constant_mask: 0 };
            }
        }
        let start = block.start + at as i64;
        let seconds = start as f64 / self.rate;
        let Pulse { tempo, beat, bar: long } = block.pulse.after(at as f64 / self.rate);
        let bar = (beat / f64::from(long)).floor();
        let transport = Transport {
            header: EventHeader { size: size_of::<Transport>() as u32, time: 0, space: 0, kind: EVENT_TRANSPORT, flags: 0 },
            flags: HAS_TEMPO | HAS_BEATS | HAS_SECONDS | HAS_TIME_SIGNATURE | IS_PLAYING,
            beats: (beat * ONE) as i64,
            seconds: (seconds * ONE) as i64,
            tempo,
            tempo_inc: 0.0,
            loop_start_beats: 0,
            loop_end_beats: 0,
            loop_start_seconds: 0,
            loop_end_seconds: 0,
            bar_start: (bar * f64::from(long) * ONE) as i64,
            bar_number: bar as i32,
            signature_num: long as u16,
            signature_denom: 4,
        };
        let (events, said) = (in_events(&self.events), out_events(&self.asked.hands));
        self.asked.flush.store(false, Ordering::Release);
        let process = Process {
            steady_time: self.steady,
            frames: n as u32,
            transport: &transport,
            inputs: self.buffers.0.as_ptr(),
            outputs: self.buffers.1.as_mut_ptr(),
            inputs_count: self.buffers.0.len() as u32,
            outputs_count: self.buffers.1.len() as u32,
            in_events: &events,
            out_events: &said,
        };
        self.steady += n as i64;
        // SAFETY: on the thread of the sound, started; rooms of `MOST` samples for all the channels it has.
        let status = without_tiny_numbers(|| unsafe { call!(self.at, process, &process) });
        if status.is_none_or(|s| s == PROCESS_ERROR) {
            return Err("it could not play".into());
        }
        take(&mut self.outs, at, n, self.only, &mut block.sound);
        Ok(())
    }

    fn idle(&mut self, changes: &[Change]) -> Result<(), String> {
        let told = self.asked.flush.swap(false, Ordering::AcqRel);
        if (changes.is_empty() && !told) || self.state.check().is_err() {
            return Ok(());
        }
        self.events.clear();
        self.events.extend(changes.iter().map(|c| event(&Change { at: 0, ..*c })));
        *lock(&self.asked.playing) = Some(std::thread::current().id());
        let params: *const PluginParams = self.params;
        // SAFETY: on the thread of the sound, the plug-in active, nothing playing meanwhile.
        unsafe {
            if let Some(flush) = params.as_ref().and_then(|p| p.flush) {
                flush(self.at.0, &in_events(&self.events), &out_events(&self.asked.hands));
            }
        }
        Ok(())
    }

    fn forget(&mut self) -> bool {
        // SAFETY: on the thread of the sound, the plug-in active.
        unsafe { call!(self.at, reset) }.is_some()
    }

    fn pause(&mut self) {
        if std::mem::take(&mut self.started) {
            // SAFETY: on the thread of the sound, started.
            unsafe { call!(self.at, stop_processing) };
        }
    }

    fn late(&self) -> u32 {
        self.state.late.load(Ordering::Acquire)
    }
}
