//! What a host of effects needs of CLAP (<https://github.com/free-audio/clap>, version 1.2.11, MIT license,
//! copyright 2021 Alexandre Bique), as it is in memory: structures and functions of the C language.
//!
//! A function that a plug-in left out is `None`. What it answers by yes or no is read as a number: a
//! `bool` of Rust may only be 0 or 1.

use std::ffi::{CStr, c_char, c_void};

pub type Yes = u8;
/// A function of the C language, or none.
macro_rules! f {
    (($($a:ty),*) $(-> $r:ty)?) => { Option<unsafe extern "C" fn($($a),*) $(-> $r)?> };
}

pub const INVALID: u32 = u32::MAX;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub revision: u32,
}

pub const VERSION: Version = Version { major: 1, minor: 2, revision: 11 };

/// The variable `clap_entry` of the library.
#[repr(C)]
pub struct Entry {
    pub version: Version,
    pub init: f!((*const c_char) -> Yes),
    pub deinit: f!(()),
    pub get_factory: f!((*const c_char) -> *const c_void),
}

pub const FACTORY: &CStr = c"clap.plugin-factory";

#[repr(C)]
pub struct Factory {
    pub count: f!((*const Factory) -> u32),
    pub descriptor: f!((*const Factory, u32) -> *const Descriptor),
    pub create: f!((*const Factory, *const Host, *const c_char) -> *const Plugin),
}

#[repr(C)]
pub struct Descriptor {
    pub version: Version,
    pub id: *const c_char,
    pub name: *const c_char,
    pub vendor: *const c_char,
    pub url: *const c_char,
    pub manual_url: *const c_char,
    pub support_url: *const c_char,
    pub plugin_version: *const c_char,
    pub description: *const c_char,
    /// Words that say what it is, up to a null.
    pub features: *const *const c_char,
}

#[repr(C)]
pub struct Plugin {
    pub descriptor: *const Descriptor,
    pub data: *mut c_void,
    pub init: f!((*const Plugin) -> Yes),
    pub destroy: f!((*const Plugin)),
    pub activate: f!((*const Plugin, f64, u32, u32) -> Yes),
    pub deactivate: f!((*const Plugin)),
    pub start_processing: f!((*const Plugin) -> Yes),
    pub stop_processing: f!((*const Plugin)),
    pub reset: f!((*const Plugin)),
    pub process: f!((*const Plugin, *const Process) -> i32),
    pub get_extension: f!((*const Plugin, *const c_char) -> *const c_void),
    pub on_main_thread: f!((*const Plugin)),
}

#[repr(C)]
pub struct Host {
    pub version: Version,
    pub data: *mut c_void,
    pub name: *const c_char,
    pub vendor: *const c_char,
    pub url: *const c_char,
    pub host_version: *const c_char,
    pub get_extension: f!((*const Host, *const c_char) -> *const c_void),
    pub request_restart: f!((*const Host)),
    pub request_process: f!((*const Host)),
    pub request_callback: f!((*const Host)),
}

/// What [`Plugin::process`] answers when it could not.
pub const PROCESS_ERROR: i32 = 0;

#[repr(C)]
pub struct Process {
    pub steady_time: i64,
    pub frames: u32,
    pub transport: *const Transport,
    pub inputs: *const Buffer,
    pub outputs: *mut Buffer,
    pub inputs_count: u32,
    pub outputs_count: u32,
    pub in_events: *const InEvents,
    pub out_events: *const OutEvents,
}

#[repr(C)]
pub struct Buffer {
    pub data32: *mut *mut f32,
    pub data64: *mut *mut f64,
    pub channels: u32,
    pub latency: u32,
    pub constant_mask: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EventHeader {
    pub size: u32,
    pub time: u32,
    pub space: u16,
    pub kind: u16,
    pub flags: u32,
}

pub const EVENT_PARAM_VALUE: u16 = 5;
/// Someone takes a setting in the window, and lets go of it.
pub const EVENT_GESTURE_BEGIN: u16 = 7;
pub const EVENT_GESTURE_END: u16 = 8;
pub const EVENT_TRANSPORT: u16 = 9;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ParamValue {
    pub header: EventHeader,
    pub param: u32,
    pub cookie: *mut c_void,
    pub note: i32,
    pub port: i16,
    pub channel: i16,
    pub key: i16,
    pub value: f64,
}

/// [`EVENT_GESTURE_BEGIN`] and [`EVENT_GESTURE_END`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Gesture {
    pub header: EventHeader,
    pub param: u32,
}

pub const HAS_TEMPO: u32 = 1;
pub const HAS_BEATS: u32 = 1 << 1;
pub const HAS_SECONDS: u32 = 1 << 2;
pub const HAS_TIME_SIGNATURE: u32 = 1 << 3;
pub const IS_PLAYING: u32 = 1 << 4;
/// One beat, or one second, in the whole numbers of a [`Transport`].
pub const ONE: f64 = (1u64 << 31) as f64;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Transport {
    pub header: EventHeader,
    pub flags: u32,
    pub beats: i64,
    pub seconds: i64,
    pub tempo: f64,
    pub tempo_inc: f64,
    pub loop_start_beats: i64,
    pub loop_end_beats: i64,
    pub loop_start_seconds: i64,
    pub loop_end_seconds: i64,
    pub bar_start: i64,
    pub bar_number: i32,
    pub signature_num: u16,
    pub signature_denom: u16,
}

#[repr(C)]
pub struct InEvents {
    pub data: *mut c_void,
    pub size: f!((*const InEvents) -> u32),
    pub get: f!((*const InEvents, u32) -> *const EventHeader),
}

#[repr(C)]
pub struct OutEvents {
    pub data: *mut c_void,
    pub try_push: f!((*const OutEvents, *const EventHeader) -> Yes),
}

// ---- Extensions ---------------------------------------------------------------------------------

pub const PARAMS: &CStr = c"clap.params";
pub const STEPPED: u32 = 1;
pub const HIDDEN: u32 = 1 << 2;
pub const READ_ONLY: u32 = 1 << 3;
pub const BYPASS: u32 = 1 << 4;
pub const AUTOMATABLE: u32 = 1 << 5;

#[repr(C)]
pub struct ParamInfo {
    pub id: u32,
    pub flags: u32,
    pub cookie: *mut c_void,
    pub name: [c_char; 256],
    pub module: [c_char; 1024],
    pub min: f64,
    pub max: f64,
    pub default: f64,
}

#[repr(C)]
pub struct PluginParams {
    pub count: f!((*const Plugin) -> u32),
    pub info: f!((*const Plugin, u32, *mut ParamInfo) -> Yes),
    pub value: f!((*const Plugin, u32, *mut f64) -> Yes),
    pub to_text: f!((*const Plugin, u32, f64, *mut c_char, u32) -> Yes),
    pub from_text: f!((*const Plugin, u32, *const c_char, *mut f64) -> Yes),
    pub flush: f!((*const Plugin, *const InEvents, *const OutEvents)),
}

#[repr(C)]
pub struct HostParams {
    pub rescan: f!((*const Host, u32)),
    pub clear: f!((*const Host, u32, u32)),
    pub request_flush: f!((*const Host)),
}

pub const AUDIO_PORTS: &CStr = c"clap.audio-ports";
pub const MAIN_PORT: u32 = 1;

#[repr(C)]
pub struct PortInfo {
    pub id: u32,
    pub name: [c_char; 256],
    pub flags: u32,
    pub channels: u32,
    pub kind: *const c_char,
    pub in_place: u32,
}

#[repr(C)]
pub struct PluginPorts {
    pub count: f!((*const Plugin, Yes) -> u32),
    pub get: f!((*const Plugin, u32, Yes, *mut PortInfo) -> Yes),
}

#[repr(C)]
pub struct HostPorts {
    pub is_rescan_supported: f!((*const Host, u32) -> Yes),
    pub rescan: f!((*const Host, u32)),
}

pub const LATENCY: &CStr = c"clap.latency";

#[repr(C)]
pub struct PluginLatency {
    pub get: f!((*const Plugin) -> u32),
}

pub const RENDER: &CStr = c"clap.render";
/// It has all its time, or none.
pub const RENDER_REALTIME: i32 = 0;
pub const RENDER_OFFLINE: i32 = 1;

#[repr(C)]
pub struct PluginRender {
    pub has_hard_realtime_requirement: f!((*const Plugin) -> Yes),
    pub set: f!((*const Plugin, i32) -> Yes),
}

/// `clap_host_latency`, `clap_host_tail` and `clap_host_state`: something has changed.
#[repr(C)]
pub struct HostChanged {
    pub changed: f!((*const Host)),
}

/// [`HostParams::rescan`]: its values are others.
pub const RESCAN_VALUES: u32 = 1;

pub const STATE: &CStr = c"clap.state";

#[repr(C)]
pub struct PluginState {
    pub save: f!((*const Plugin, *const OutStream) -> Yes),
    pub load: f!((*const Plugin, *const InStream) -> Yes),
}

/// What it reads from: how many bytes were read, 0 at the end, -1 when it went wrong.
#[repr(C)]
pub struct InStream {
    pub data: *mut c_void,
    pub read: f!((*const InStream, *mut c_void, u64) -> i64),
}

#[repr(C)]
pub struct OutStream {
    pub data: *mut c_void,
    pub write: f!((*const OutStream, *const c_void, u64) -> i64),
}

pub const GUI: &CStr = c"clap.gui";
/// The windows of Windows: sizes are in real pixels.
pub const WIN32: &CStr = c"win32";

#[repr(C)]
pub struct Window {
    pub api: *const c_char,
    pub at: *mut c_void,
}

#[repr(C)]
pub struct PluginGui {
    /// Of which kind, and whether it floats on its own rather than in a window of ours.
    pub is_api_supported: f!((*const Plugin, *const c_char, Yes) -> Yes),
    pub get_preferred_api: f!((*const Plugin, *mut *const c_char, *mut Yes) -> Yes),
    pub create: f!((*const Plugin, *const c_char, Yes) -> Yes),
    pub destroy: f!((*const Plugin)),
    pub set_scale: f!((*const Plugin, f64) -> Yes),
    pub get_size: f!((*const Plugin, *mut u32, *mut u32) -> Yes),
    pub can_resize: f!((*const Plugin) -> Yes),
    pub get_resize_hints: f!((*const Plugin, *mut c_void) -> Yes),
    pub adjust_size: f!((*const Plugin, *mut u32, *mut u32) -> Yes),
    pub set_size: f!((*const Plugin, u32, u32) -> Yes),
    pub set_parent: f!((*const Plugin, *const Window) -> Yes),
    pub set_transient: f!((*const Plugin, *const Window) -> Yes),
    pub suggest_title: f!((*const Plugin, *const c_char)),
    pub show: f!((*const Plugin) -> Yes),
    pub hide: f!((*const Plugin) -> Yes),
}

#[repr(C)]
pub struct HostGui {
    pub resize_hints_changed: f!((*const Host)),
    pub request_resize: f!((*const Host, u32, u32) -> Yes),
    pub request_show: f!((*const Host) -> Yes),
    pub request_hide: f!((*const Host) -> Yes),
    pub closed: f!((*const Host, Yes)),
}

pub const TAIL: &CStr = c"clap.tail";

pub const TIMER: &CStr = c"clap.timer-support";

#[repr(C)]
pub struct PluginTimer {
    pub on_timer: f!((*const Plugin, u32)),
}

#[repr(C)]
pub struct HostTimer {
    pub register: f!((*const Host, u32, *mut u32) -> Yes),
    pub unregister: f!((*const Host, u32) -> Yes),
}

pub const THREAD_CHECK: &CStr = c"clap.thread-check";

#[repr(C)]
pub struct HostThreads {
    pub is_main: f!((*const Host) -> Yes),
    pub is_audio: f!((*const Host) -> Yes),
}

pub const LOG: &CStr = c"clap.log";

#[repr(C)]
pub struct HostLog {
    pub log: f!((*const Host, i32, *const c_char)),
}

/// A text of a plug-in, which may not be there.
///
/// # Safety
/// `text` is null or ends by a zero.
pub unsafe fn text(text: *const c_char) -> String {
    if text.is_null() { String::new() } else { unsafe { CStr::from_ptr(text) }.to_string_lossy().trim().to_owned() }
}

/// A text in a place of a given size.
pub fn text_in(text: &[c_char]) -> String {
    let bytes: Vec<u8> = text.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sizes that a compiler of the C language gives them, on 64 bits.
    #[test]
    fn structures_have_the_size_of_those_of_c() {
        let sizes = [
            (size_of::<Entry>(), 40),
            (size_of::<Descriptor>(), 88),
            (size_of::<Plugin>(), 96),
            (size_of::<Host>(), 88),
            (size_of::<Process>(), 64),
            (size_of::<Buffer>(), 32),
            (size_of::<EventHeader>(), 16),
            (size_of::<ParamValue>(), 56),
            (size_of::<Transport>(), 104),
            (size_of::<ParamInfo>(), 1320),
            (size_of::<PortInfo>(), 288),
            (size_of::<Gesture>(), 20),
            (size_of::<InStream>(), 16),
            (size_of::<Window>(), 16),
            (size_of::<PluginGui>(), 120),
        ];
        assert!(sizes.iter().all(|(a, b)| a == b), "{sizes:?}");
    }
}
