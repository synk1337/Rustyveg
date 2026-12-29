//! What a host of effects needs of VST 3 (<https://github.com/steinbergmedia/vst3_pluginterfaces>, version
//! 3.8.1, MIT license, copyright 2026 Steinberg Media Technologies GmbH), as it is in memory. VST is a
//! trademark of Steinberg Media Technologies GmbH.
//!
//! An object is a pointer to a pointer to its functions, those of its parents first ([`Unknown`]), as in the
//! COM of Windows. On other systems than Windows the identifiers are laid out otherwise ([`tuid`]).

use std::ffi::{c_char, c_void};

pub type Tuid = [u8; 16];
pub type Status = i32;
pub type Text128 = [u16; 128];

pub const OK: Status = 0;
pub const FALSE: Status = 1;
pub const NO_INTERFACE: Status = 0x8000_4002_u32 as i32;
pub const NOT_IMPLEMENTED: Status = 0x8000_4001_u32 as i32;
pub const INVALID: Status = 0x8007_0057_u32 as i32;

/// An identifier from its four numbers, as Windows lays it out.
pub const fn tuid(a: u32, b: u32, c: u32, d: u32) -> Tuid {
    let (a, b, c, d) = (if cfg!(windows) { a.to_le_bytes() } else { a.to_be_bytes() }, b.to_be_bytes(), c.to_be_bytes(), d.to_be_bytes());
    let b = if cfg!(windows) { [b[1], b[0], b[3], b[2]] } else { b };
    [a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3], d[0], d[1], d[2], d[3]]
}

/// The identifier in 32 letters, as it is written everywhere.
pub fn written(id: &Tuid) -> String {
    // The same exchange puts it back in the order of its numbers.
    let n = |i: usize| u32::from_be_bytes([id[i], id[i + 1], id[i + 2], id[i + 3]]);
    tuid(n(0), n(4), n(8), n(12)).iter().map(|b| format!("{b:02X}")).collect()
}

pub const UNKNOWN: Tuid = tuid(0x00000000, 0x00000000, 0xC0000000, 0x00000046);
pub const PLUGIN_BASE: Tuid = tuid(0x22888DDB, 0x156E45AE, 0x8358B348, 0x08190625);
pub const FACTORY: Tuid = tuid(0x7A4D811C, 0x52114A1F, 0xAED9D2EE, 0x0B43BF9F);
pub const FACTORY_2: Tuid = tuid(0x0007B650, 0xF24B4C0B, 0xA464EDB9, 0xF00B2ABB);
pub const FACTORY_3: Tuid = tuid(0x4555A2AB, 0xC1234E57, 0x9B122910, 0x36878931);
pub const STREAM: Tuid = tuid(0xC3BF6EA2, 0x30994752, 0x9B6BF990, 0x1EE33E9B);
pub const COMPONENT: Tuid = tuid(0xE831FF31, 0xF2D54301, 0x928EBBEE, 0x25697802);
pub const PROCESSOR: Tuid = tuid(0x42043F99, 0xB7DA453C, 0xA569E79D, 0x9AAEC33D);
pub const CONTROLLER: Tuid = tuid(0xDCD7BBE3, 0x7742448D, 0xA874AACC, 0x979C759E);
pub const HANDLER: Tuid = tuid(0x93A0BEA3, 0x0BD045DB, 0x8E890B0C, 0xC1E46AC6);
pub const HANDLER_2: Tuid = tuid(0xF040B4B3, 0xA36045EC, 0xABCDC045, 0xB4D5A2CC);
pub const PLUG_VIEW: Tuid = tuid(0x5BC32507, 0xD06049EA, 0xA6151B52, 0x2B755B29);
pub const PLUG_FRAME: Tuid = tuid(0x367FAF01, 0xAFA94693, 0x8D4DA2A0, 0xED0882A3);
pub const CONTENT_SCALE: Tuid = tuid(0x65ED9690, 0x8AC44525, 0x8AADEF7A, 0x72EA703F);
pub const CONNECTION: Tuid = tuid(0x70A4156F, 0x6E6E4026, 0x989148BF, 0xAA60D8D1);
pub const HOST: Tuid = tuid(0x58E595CC, 0xDB2D4969, 0x8B6AAF8C, 0x36A664E5);
pub const MESSAGE: Tuid = tuid(0x936F033B, 0xC6C047DB, 0xBB0882F8, 0x13C1E613);
pub const ATTRIBUTES: Tuid = tuid(0x1E5F0AEB, 0xCC7F4533, 0xA2544011, 0x38AD5EE4);
pub const VALUE_QUEUE: Tuid = tuid(0x01263A18, 0xED074F6F, 0x98C9D356, 0x4686F9BA);
pub const CHANGES: Tuid = tuid(0xA4779663, 0x0BB64A56, 0xB44384A8, 0x466FEB9D);
pub const EVENT_LIST: Tuid = tuid(0x3A2C4214, 0x346349FE, 0xB2C4F397, 0xB9695A44);

/// An object: what it points to begins by its functions.
pub type Object<V> = *mut *const V;

/// The functions of an interface: its name, then what each one takes after the object, and what it gives.
macro_rules! interface {
    ($(#[$doc:meta])* $name:ident: $($parent:ident: $parents:ty,)? { $($f:ident($($a:ty),*) $(-> $r:ty)?;)* }) => {
        $(#[$doc])*
        #[repr(C)]
        #[derive(Clone, Copy)]
        pub struct $name {
            $(pub $parent: $parents,)?
            $(pub $f: unsafe extern "system" fn(*mut c_void $(, $a)*) $(-> $r)?,)*
        }
    };
}

interface!(Unknown: { query(*const Tuid, *mut *mut c_void) -> Status; add_ref() -> u32; release() -> u32; });

interface!(Base: unknown: Unknown, { initialize(*mut c_void) -> Status; terminate() -> Status; });

interface!(
    /// With what its second and third versions added, only there by their own names.
    Factory: unknown: Unknown, {
        factory_info(*mut c_void) -> Status;
        count() -> i32;
        class(i32, *mut Class) -> Status;
        create(*const Tuid, *const Tuid, *mut *mut c_void) -> Status;
        class_2(i32, *mut Class2) -> Status;
        class_unicode(i32, *mut ClassW) -> Status;
        set_host(*mut c_void) -> Status;
    }
);

interface!(Stream: unknown: Unknown, {
    read(*mut c_void, i32, *mut i32) -> Status;
    write(*mut c_void, i32, *mut i32) -> Status;
    seek(i64, i32, *mut i64) -> Status;
    tell(*mut i64) -> Status;
});

interface!(Component: base: Base, {
    controller_class(*mut Tuid) -> Status;
    set_io_mode(i32) -> Status;
    bus_count(i32, i32) -> i32;
    bus_info(i32, i32, i32, *mut BusInfo) -> Status;
    routing_info(*mut c_void, *mut c_void) -> Status;
    activate_bus(i32, i32, i32, u8) -> Status;
    set_active(u8) -> Status;
    set_state(*mut c_void) -> Status;
    get_state(*mut c_void) -> Status;
});

interface!(Processor: unknown: Unknown, {
    set_arrangements(*mut u64, i32, *mut u64, i32) -> Status;
    arrangement(i32, i32, *mut u64) -> Status;
    can_process(i32) -> Status;
    latency() -> u32;
    setup(*mut Setup) -> Status;
    set_processing(u8) -> Status;
    process(*mut Data) -> Status;
    tail() -> u32;
});

interface!(Controller: base: Base, {
    set_component_state(*mut c_void) -> Status;
    set_state(*mut c_void) -> Status;
    get_state(*mut c_void) -> Status;
    count() -> i32;
    info(i32, *mut ParamInfo) -> Status;
    to_text(u32, f64, *mut Text128) -> Status;
    from_text(u32, *mut u16, *mut f64) -> Status;
    to_plain(u32, f64) -> f64;
    from_plain(u32, f64) -> f64;
    value(u32) -> f64;
    set_value(u32, f64) -> Status;
    set_handler(*mut c_void) -> Status;
    create_view(*const c_char) -> *mut c_void;
});

interface!(Handler: unknown: Unknown, {
    begin_edit(u32) -> Status;
    perform_edit(u32, f64) -> Status;
    end_edit(u32) -> Status;
    restart(i32) -> Status;
});

interface!(
    /// What its second version added, another object for the plug-in.
    Handler2: unknown: Unknown, {
        set_dirty(u8) -> Status;
        request_open_editor(*const c_char) -> Status;
        start_group_edit() -> Status;
        finish_group_edit() -> Status;
    }
);

/// The window of a plug-in ([`Controller::create_view`]), and the kind of place it is put in.
pub const EDITOR: &std::ffi::CStr = c"editor";
pub const HWND: &std::ffi::CStr = c"HWND";

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

interface!(PlugView: unknown: Unknown, {
    is_supported(*const c_char) -> Status;
    attached(*mut c_void, *const c_char) -> Status;
    removed() -> Status;
    on_wheel(f32) -> Status;
    on_key_down(u16, i16, i16) -> Status;
    on_key_up(u16, i16, i16) -> Status;
    size(*mut ViewRect) -> Status;
    on_size(*mut ViewRect) -> Status;
    on_focus(u8) -> Status;
    set_frame(*mut c_void) -> Status;
    can_resize() -> Status;
    check_size(*mut ViewRect) -> Status;
});

interface!(PlugFrame: unknown: Unknown, { resize_view(*mut c_void, *mut ViewRect) -> Status; });

interface!(ContentScale: unknown: Unknown, { set_scale(f32) -> Status; });

interface!(Connection: unknown: Unknown, {
    connect(*mut c_void) -> Status;
    disconnect(*mut c_void) -> Status;
    notify(*mut c_void) -> Status;
});

interface!(HostApplication: unknown: Unknown, {
    name(*mut Text128) -> Status;
    create(*const Tuid, *const Tuid, *mut *mut c_void) -> Status;
});

interface!(Message: unknown: Unknown, {
    id() -> *const c_char;
    set_id(*const c_char);
    attributes() -> *mut c_void;
});

interface!(Attributes: unknown: Unknown, {
    set_int(*const c_char, i64) -> Status;
    get_int(*const c_char, *mut i64) -> Status;
    set_float(*const c_char, f64) -> Status;
    get_float(*const c_char, *mut f64) -> Status;
    set_string(*const c_char, *const u16) -> Status;
    get_string(*const c_char, *mut u16, u32) -> Status;
    set_binary(*const c_char, *const c_void, u32) -> Status;
    get_binary(*const c_char, *mut *const c_void, *mut u32) -> Status;
});

interface!(ValueQueue: unknown: Unknown, {
    param() -> u32;
    count() -> i32;
    point(i32, *mut i32, *mut f64) -> Status;
    add(i32, f64, *mut i32) -> Status;
});

interface!(Changes: unknown: Unknown, {
    count() -> i32;
    queue(i32) -> *mut c_void;
    add(*const u32, *mut i32) -> *mut c_void;
});

interface!(EventList: unknown: Unknown, {
    count() -> i32;
    get(i32, *mut c_void) -> Status;
    add(*mut c_void) -> Status;
});

/// The category of the classes that make a sound: the others are their windows.
pub const AUDIO_CLASS: &str = "Audio Module Class";

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Class {
    pub id: Tuid,
    pub cardinality: i32,
    pub category: [c_char; 32],
    pub name: [c_char; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Class2 {
    pub id: Tuid,
    pub cardinality: i32,
    pub category: [c_char; 32],
    pub name: [c_char; 64],
    pub flags: u32,
    /// What it is, words with bars between them.
    pub kinds: [c_char; 128],
    pub vendor: [c_char; 64],
    pub version: [c_char; 64],
    pub sdk: [c_char; 64],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClassW {
    pub id: Tuid,
    pub cardinality: i32,
    pub category: [c_char; 32],
    pub name: [u16; 64],
    pub flags: u32,
    pub kinds: [c_char; 128],
    pub vendor: [u16; 64],
    pub version: [u16; 64],
    pub sdk: [u16; 64],
}

pub const AUDIO: i32 = 0;
pub const INPUT: i32 = 0;
pub const OUTPUT: i32 = 1;
pub const MAIN_BUS: i32 = 0;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BusInfo {
    pub media: i32,
    pub direction: i32,
    pub channels: i32,
    pub name: Text128,
    pub kind: i32,
    pub flags: u32,
}

/// One place to listen from, and two (left, right).
pub const MONO: u64 = 1 << 19;
pub const STEREO: u64 = 3;

pub const CAN_AUTOMATE: i32 = 1;
pub const READ_ONLY: i32 = 1 << 1;
pub const HIDDEN: i32 = 1 << 4;
pub const BYPASS: i32 = 1 << 16;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ParamInfo {
    pub id: u32,
    pub title: Text128,
    pub short_title: Text128,
    pub units: Text128,
    pub steps: i32,
    pub default: f64,
    pub unit: i32,
    pub flags: i32,
}

/// Why it asks to be started again ([`Handler::restart`]).
pub const RELOAD: i32 = 1;
pub const IO_CHANGED: i32 = 1 << 1;
/// Its values are others: it took a set of them.
pub const VALUES_CHANGED: i32 = 1 << 2;
pub const LATENCY_CHANGED: i32 = 1 << 3;

pub const REALTIME: i32 = 0;
pub const OFFLINE: i32 = 2;
/// Samples of 32 bits.
pub const SAMPLE_32: i32 = 0;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Setup {
    pub mode: i32,
    pub sample_size: i32,
    pub max_block: i32,
    pub rate: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BusBuffers {
    pub channels: i32,
    pub silence: u64,
    pub buffers: *mut *mut f32,
}

#[repr(C)]
pub struct Data {
    pub mode: i32,
    pub sample_size: i32,
    pub frames: i32,
    pub inputs_count: i32,
    pub outputs_count: i32,
    pub inputs: *mut BusBuffers,
    pub outputs: *mut BusBuffers,
    pub in_changes: *mut c_void,
    pub out_changes: *mut c_void,
    pub in_events: *mut c_void,
    pub out_events: *mut c_void,
    pub context: *mut Context,
}

pub const PLAYING: u32 = 1 << 1;
pub const MUSIC_TIME_VALID: u32 = 1 << 9;
pub const TEMPO_VALID: u32 = 1 << 10;
pub const BAR_VALID: u32 = 1 << 11;
pub const SIGNATURE_VALID: u32 = 1 << 13;
pub const CONTINUOUS_VALID: u32 = 1 << 17;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Context {
    pub state: u32,
    pub rate: f64,
    pub samples: i64,
    pub system_time: i64,
    pub continuous: i64,
    pub music: f64,
    pub bar: f64,
    pub cycle_start: f64,
    pub cycle_end: f64,
    pub tempo: f64,
    pub signature_num: i32,
    pub signature_denom: i32,
    pub chord: [u16; 2],
    pub smpte_offset: i32,
    pub frame_rate: [u32; 2],
    pub to_next_clock: i32,
}

/// A text in letters of 16 bits, up to its zero.
pub fn wide_in(text: &[u16]) -> String {
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end]).trim().to_owned()
}

/// `text` in a place of a given size, with its zero.
pub fn wide_to<const N: usize>(text: &str) -> [u16; N] {
    let mut to = [0; N];
    to.iter_mut().take(N - 1).zip(text.encode_utf16()).for_each(|(to, c)| *to = c);
    to
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sizes that the compiler of its authors gives them, on 64 bits.
    #[test]
    fn structures_have_the_size_of_those_of_the_interfaces() {
        let sizes = [
            (size_of::<Class>(), 116),
            (size_of::<Class2>(), 440),
            (size_of::<ClassW>(), 696),
            (size_of::<BusInfo>(), 276),
            (size_of::<ParamInfo>(), 792),
            (size_of::<Setup>(), 24),
            (size_of::<BusBuffers>(), 24),
            (size_of::<Data>(), 80),
            (size_of::<Context>(), 112),
        ];
        assert!(sizes.iter().all(|(a, b)| a == b), "{sizes:?}");
    }

    #[test]
    fn identifiers_are_written_as_everywhere() {
        let id = tuid(0x7A4D811C, 0x52114A1F, 0xAED9D2EE, 0x0B43BF9F);
        assert_eq!(written(&id), "7A4D811C52114A1FAED9D2EE0B43BF9F");
        #[cfg(windows)]
        assert_eq!(id[..8], [0x1C, 0x81, 0x4D, 0x7A, 0x11, 0x52, 0x1F, 0x4A]);
    }
}
