//! What a VST 3 plug-in expects its host to have: objects of ours, made here.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::com::{Com, Held, Ours};
use crate::hands::Hands;
use crate::serve::lock;
use crate::vst3::*;
use crate::window;

/// The host itself: its name, and the messages that the two halves of a plug-in send each other.
pub type Host = Held<HostApplication, ()>;

pub fn host() -> Host {
    unsafe extern "system" fn name(_: *mut c_void, to: *mut Text128) -> Status {
        if to.is_null() {
            return INVALID;
        }
        unsafe { to.write(wide_to("Rustyveg")) };
        OK
    }
    unsafe extern "system" fn create(_: *mut c_void, class: *const Tuid, _: *const Tuid, to: *mut *mut c_void) -> Status {
        if class.is_null() || to.is_null() {
            return INVALID;
        }
        let made = match unsafe { *class } {
            MESSAGE => message().give(),
            ATTRIBUTES => attributes().give(),
            _ => std::ptr::null_mut(),
        };
        unsafe { to.write(made) };
        if made.is_null() { NO_INTERFACE } else { OK }
    }
    static FUNCTIONS: HostApplication = HostApplication { unknown: Ours::<HostApplication, ()>::UNKNOWN, name, create };
    Ours::held(&FUNCTIONS, &[HOST], ())
}

struct Letter {
    name: Mutex<CString>,
    attributes: Held<Attributes, Values>,
}

fn message() -> Held<Message, Letter> {
    type Made = Ours<Message, Letter>;
    unsafe extern "system" fn id(at: *mut c_void) -> *const c_char {
        lock(&unsafe { Made::inside(at) }.name).as_ptr()
    }
    unsafe extern "system" fn set_id(at: *mut c_void, name: *const c_char) {
        if !name.is_null() {
            *lock(&unsafe { Made::inside(at) }.name) = unsafe { CStr::from_ptr(name) }.to_owned();
        }
    }
    unsafe extern "system" fn list(at: *mut c_void) -> *mut c_void {
        unsafe { Made::inside(at) }.attributes.at()
    }
    static FUNCTIONS: Message = Message { unknown: Made::UNKNOWN, id, set_id, attributes: list };
    Ours::held(&FUNCTIONS, &[MESSAGE], Letter { name: Mutex::default(), attributes: attributes() })
}

enum Value {
    Int(i64),
    Float(f64),
    Text(Vec<u16>),
    Bytes(Box<[u8]>),
}

type Values = Mutex<HashMap<CString, Value>>;

fn attributes() -> Held<Attributes, Values> {
    type Made = Ours<Attributes, Values>;
    /// Keeps what is given under its name.
    unsafe fn keep(at: *mut c_void, name: *const c_char, value: Value) -> Status {
        if name.is_null() {
            return INVALID;
        }
        lock(unsafe { Made::inside(at) }).insert(unsafe { CStr::from_ptr(name) }.to_owned(), value);
        OK
    }
    /// What was kept under a name, if it is of the kind that `read` takes.
    unsafe fn find(at: *mut c_void, name: *const c_char, read: impl FnOnce(&Value) -> bool) -> Status {
        let found = !name.is_null() && lock(unsafe { Made::inside(at) }).get(unsafe { CStr::from_ptr(name) }).is_some_and(read);
        if found { OK } else { FALSE }
    }
    unsafe extern "system" fn set_int(at: *mut c_void, name: *const c_char, n: i64) -> Status {
        unsafe { keep(at, name, Value::Int(n)) }
    }
    unsafe extern "system" fn get_int(at: *mut c_void, name: *const c_char, to: *mut i64) -> Status {
        unsafe { find(at, name, |v| matches!(v, Value::Int(n) if { to.write(*n); true })) }
    }
    unsafe extern "system" fn set_float(at: *mut c_void, name: *const c_char, n: f64) -> Status {
        unsafe { keep(at, name, Value::Float(n)) }
    }
    unsafe extern "system" fn get_float(at: *mut c_void, name: *const c_char, to: *mut f64) -> Status {
        unsafe { find(at, name, |v| matches!(v, Value::Float(n) if { to.write(*n); true })) }
    }
    unsafe extern "system" fn set_string(at: *mut c_void, name: *const c_char, text: *const u16) -> Status {
        if text.is_null() {
            return INVALID;
        }
        unsafe {
            let long = (0..).find(|i| *text.add(*i) == 0).unwrap_or(0);
            keep(at, name, Value::Text(std::slice::from_raw_parts(text, long + 1).to_vec()))
        }
    }
    unsafe extern "system" fn get_string(at: *mut c_void, name: *const c_char, to: *mut u16, bytes: u32) -> Status {
        let room = bytes as usize / 2;
        let read = |v: &Value| {
            let Value::Text(text) = v else { return false };
            let n = text.len().min(room);
            if n > 0 {
                unsafe {
                    std::ptr::copy_nonoverlapping(text.as_ptr(), to, n);
                    to.add(n - 1).write(0);
                }
            }
            n > 0
        };
        unsafe { find(at, name, read) }
    }
    unsafe extern "system" fn set_binary(at: *mut c_void, name: *const c_char, data: *const c_void, bytes: u32) -> Status {
        if data.is_null() && bytes > 0 {
            return INVALID;
        }
        let all = if bytes == 0 { Box::default() } else { unsafe { std::slice::from_raw_parts(data.cast::<u8>(), bytes as usize) }.into() };
        unsafe { keep(at, name, Value::Bytes(all)) }
    }
    unsafe extern "system" fn get_binary(at: *mut c_void, name: *const c_char, to: *mut *const c_void, bytes: *mut u32) -> Status {
        let read = |v: &Value| {
            let Value::Bytes(all) = v else { return false };
            unsafe {
                to.write(all.as_ptr().cast());
                bytes.write(all.len() as u32);
            }
            true
        };
        unsafe { find(at, name, read) }
    }
    static FUNCTIONS: Attributes = Attributes { unknown: Made::UNKNOWN, set_int, get_int, set_float, get_float, set_string, get_string, set_binary, get_binary };
    Ours::held(&FUNCTIONS, &[ATTRIBUTES], Values::default())
}

/// What the plug-in tells about itself.
#[derive(Default)]
pub struct Asked {
    /// It asks to be started again.
    pub restart: AtomicBool,
    /// It is being told values, or given what it keeps: what it says about it is nobody's doing.
    pub told: AtomicBool,
    pub hands: Arc<Hands>,
}

/// What the first of them holds: what they are about, and the second one.
type Both = (Arc<Asked>, Held<Handler2, Arc<Asked>>);
pub type Told = Held<Handler, Both>;

/// The one it tells what is done in its window, and the same by what its second version added: another
/// object, on the same things.
pub fn handler(asked: Arc<Asked>) -> Told {
    type Made = Ours<Handler, Both>;
    type More = Ours<Handler2, Arc<Asked>>;
    unsafe extern "system" fn query(at: *mut c_void, id: *const Tuid, to: *mut *mut c_void) -> Status {
        unsafe {
            if id.is_null() || to.is_null() || *id != HANDLER_2 {
                return (Made::UNKNOWN.query)(at, id, to);
            }
            let more = Made::inside(at).1.at();
            (More::UNKNOWN.query)(more, id, to)
        }
    }
    /// Unless it only repeats what it is told.
    unsafe fn by_hand<'a>(at: *mut c_void) -> Option<&'a Hands> {
        let asked: &'a Asked = &unsafe { Made::inside(at) }.0;
        (!asked.told.load(Ordering::Acquire)).then_some(&asked.hands)
    }
    unsafe extern "system" fn begin(at: *mut c_void, setting: u32) -> Status {
        unsafe { by_hand(at) }.inspect(|h| h.begin(setting));
        OK
    }
    unsafe extern "system" fn perform(at: *mut c_void, setting: u32, value: f64) -> Status {
        if let Some(hands) = unsafe { by_hand(at) } {
            hands.value(setting, value);
            hands.aside(setting, value);
        }
        OK
    }
    unsafe extern "system" fn end(at: *mut c_void, setting: u32) -> Status {
        unsafe { by_hand(at) }.inspect(|h| h.end(setting));
        OK
    }
    unsafe extern "system" fn restart(at: *mut c_void, why: i32) -> Status {
        if why & (RELOAD | IO_CHANGED | LATENCY_CHANGED) != 0 {
            unsafe { Made::inside(at) }.0.restart.store(true, Ordering::Release);
        }
        if why & (RELOAD | VALUES_CHANGED) != 0 {
            unsafe { by_hand(at) }.inspect(|h| h.dirty());
        }
        OK
    }
    unsafe extern "system" fn dirty(at: *mut c_void, yes: u8) -> Status {
        let asked = unsafe { More::inside(at) };
        if yes != 0 && !asked.told.load(Ordering::Acquire) {
            asked.hands.dirty();
        }
        OK
    }
    unsafe extern "system" fn no_window(_: *mut c_void, _: *const c_char) -> Status {
        FALSE
    }
    unsafe extern "system" fn group(_: *mut c_void) -> Status {
        OK
    }
    static MORE: Handler2 = Handler2 { unknown: More::UNKNOWN, set_dirty: dirty, request_open_editor: no_window, start_group_edit: group, finish_group_edit: group };
    static FUNCTIONS: Handler = Handler { unknown: Unknown { query, ..Made::UNKNOWN }, begin_edit: begin, perform_edit: perform, end_edit: end, restart };
    let more = Ours::held(&MORE, &[HANDLER_2], asked.clone());
    Ours::held(&FUNCTIONS, &[HANDLER], (asked, more))
}

/// The frame of a window, as the plug-in sees it: our window, none before it is in it, and whether its size is
/// being changed.
pub type Around = (AtomicIsize, AtomicBool);

pub fn around() -> Held<PlugFrame, Around> {
    type Made = Ours<PlugFrame, Around>;
    unsafe extern "system" fn resize(at: *mut c_void, view: *mut c_void, to: *mut ViewRect) -> Status {
        if view.is_null() || to.is_null() {
            return INVALID;
        }
        let ((frame, busy), rect) = unsafe { (Made::inside(at), &mut *to) };
        let frame = frame.load(Ordering::Acquire);
        if frame == 0 {
            return FALSE;
        }
        if busy.swap(true, Ordering::AcqRel) {
            return OK;
        }
        let done = window::resize(frame, [rect.right - rect.left, rect.bottom - rect.top]);
        if done {
            // It expects to be told before this returns.
            // SAFETY: a view of the plug-in, which has just called.
            unsafe { ((**view.cast::<*const PlugView>()).on_size)(view, rect) };
        }
        busy.store(false, Ordering::Release);
        if done { OK } else { FALSE }
    }
    static FUNCTIONS: PlugFrame = PlugFrame { unknown: Made::UNKNOWN, resize_view: resize };
    Ours::held(&FUNCTIONS, &[PLUG_FRAME], Around::default())
}

/// What an object writes when it is asked what it keeps. Nothing: it does not keep anything.
pub fn kept<V>(object: &Com<V>, ask: unsafe extern "system" fn(*mut c_void, *mut c_void) -> Status) -> Option<Vec<u8>> {
    let state = stream(Vec::new());
    // SAFETY: one of its own functions, on the first thread.
    let yes = unsafe { ask(object.at(), state.at()) } == OK;
    let bytes = std::mem::take(&mut lock(&state).0);
    (yes && !bytes.is_empty()).then_some(bytes)
}

/// Bytes, and where the next ones go or come from.
pub type Bytes = Mutex<(Vec<u8>, usize)>;

/// A file in memory.
pub fn stream(bytes: Vec<u8>) -> Held<Stream, Bytes> {
    type Made = Ours<Stream, Bytes>;
    unsafe extern "system" fn read(at: *mut c_void, to: *mut c_void, count: i32, done: *mut i32) -> Status {
        let (bytes, place) = &mut *lock(unsafe { Made::inside(at) });
        let n = bytes.len().saturating_sub(*place).min(count.max(0) as usize);
        unsafe {
            if n > 0 {
                std::ptr::copy_nonoverlapping(bytes[*place..].as_ptr(), to.cast(), n);
            }
            if !done.is_null() {
                done.write(n as i32);
            }
        }
        *place += n;
        OK
    }
    unsafe extern "system" fn write(at: *mut c_void, from: *mut c_void, count: i32, done: *mut i32) -> Status {
        let (bytes, place) = &mut *lock(unsafe { Made::inside(at) });
        let n = count.max(0) as usize;
        if *place + n > MOST_BYTES {
            return INVALID;
        }
        if n > 0 {
            let end = *place + n;
            bytes.resize(bytes.len().max(end), 0);
            bytes[*place..end].copy_from_slice(unsafe { std::slice::from_raw_parts(from.cast(), n) });
            *place = end;
        }
        if !done.is_null() {
            unsafe { done.write(n as i32) };
        }
        OK
    }
    unsafe extern "system" fn seek(at: *mut c_void, to: i64, from: i32, done: *mut i64) -> Status {
        let (bytes, place) = &mut *lock(unsafe { Made::inside(at) });
        let base = match from {
            0 => 0,
            1 => *place as i64,
            2 => bytes.len() as i64,
            _ => return INVALID,
        };
        let Some(next) = base.checked_add(to).filter(|n| (0..=MOST_BYTES as i64).contains(n)) else { return INVALID };
        *place = next as usize;
        if !done.is_null() {
            unsafe { done.write(next) };
        }
        OK
    }
    unsafe extern "system" fn tell(at: *mut c_void, to: *mut i64) -> Status {
        if to.is_null() {
            return INVALID;
        }
        unsafe { to.write(lock(Made::inside(at)).1 as i64) };
        OK
    }
    static FUNCTIONS: Stream = Stream { unknown: Made::UNKNOWN, read, write, seek, tell };
    Ours::held(&FUNCTIONS, &[STREAM], Mutex::new((bytes, 0)))
}

/// The most the settings of a plug-in may weigh.
const MOST_BYTES: usize = 256 << 20;

/// The values that one setting takes during a block.
type Queue = Mutex<(u32, Vec<(i32, f64)>)>;

/// Those of all the settings that move: the first ones of the list, as many as are used.
pub type Moves = Mutex<(Vec<Held<ValueQueue, Queue>>, usize)>;

fn queue() -> Held<ValueQueue, Queue> {
    type Made = Ours<ValueQueue, Queue>;
    unsafe extern "system" fn param(at: *mut c_void) -> u32 {
        lock(unsafe { Made::inside(at) }).0
    }
    unsafe extern "system" fn count(at: *mut c_void) -> i32 {
        lock(unsafe { Made::inside(at) }).1.len() as i32
    }
    unsafe extern "system" fn point(at: *mut c_void, i: i32, offset: *mut i32, value: *mut f64) -> Status {
        let queue = lock(unsafe { Made::inside(at) });
        let Some((at, v)) = usize::try_from(i).ok().and_then(|i| queue.1.get(i)) else { return INVALID };
        unsafe {
            offset.write(*at);
            value.write(*v);
        }
        OK
    }
    unsafe extern "system" fn add(at: *mut c_void, offset: i32, value: f64, index: *mut i32) -> Status {
        let points = &mut lock(unsafe { Made::inside(at) }).1;
        let i = points.partition_point(|p| p.0 < offset);
        match points.get_mut(i).filter(|p| p.0 == offset) {
            Some(p) => p.1 = value,
            None => points.insert(i, (offset, value)),
        }
        if !index.is_null() {
            unsafe { index.write(i as i32) };
        }
        OK
    }
    static FUNCTIONS: ValueQueue = ValueQueue { unknown: Made::UNKNOWN, param, count, point, add };
    Ours::held(&FUNCTIONS, &[VALUE_QUEUE], Mutex::default())
}

/// The queue of a setting, a new one if it did not move yet, and its place.
fn queue_of(moves: &Moves, setting: u32) -> (*mut c_void, usize) {
    let (all, used) = &mut *lock(moves);
    let i = match all[..*used].iter().position(|q| lock(q).0 == setting) {
        Some(i) => i,
        None => {
            if *used == all.len() {
                all.push(queue());
            }
            let first = &mut *lock(&all[*used]);
            first.0 = setting;
            first.1.clear();
            *used += 1;
            *used - 1
        }
    };
    (all[i].at(), i)
}

/// The settings that move during a block; the plug-in reads those of the way in, and may write on the way
/// out.
pub fn changes() -> Held<Changes, Moves> {
    type Made = Ours<Changes, Moves>;
    unsafe extern "system" fn count(at: *mut c_void) -> i32 {
        lock(unsafe { Made::inside(at) }).1 as i32
    }
    unsafe extern "system" fn get(at: *mut c_void, i: i32) -> *mut c_void {
        let moves = lock(unsafe { Made::inside(at) });
        usize::try_from(i).ok().filter(|i| *i < moves.1).map_or(std::ptr::null_mut(), |i| moves.0[i].at())
    }
    unsafe extern "system" fn add(at: *mut c_void, setting: *const u32, index: *mut i32) -> *mut c_void {
        if setting.is_null() {
            return std::ptr::null_mut();
        }
        let (queue, i) = queue_of(unsafe { Made::inside(at) }, unsafe { *setting });
        if !index.is_null() {
            unsafe { index.write(i as i32) };
        }
        queue
    }
    static FUNCTIONS: Changes = Changes { unknown: Made::UNKNOWN, count, queue: get, add };
    Ours::held(&FUNCTIONS, &[CHANGES], Mutex::default())
}

/// The last value of each of the settings that move.
pub fn last_moves(moves: &Moves) -> Vec<(u32, f64)> {
    let (all, used) = &*lock(moves);
    all[..*used].iter().filter_map(|q| {
        let q = lock(q);
        q.1.last().map(|p| (q.0, p.1))
    }).collect()
}

/// Fills the settings that move.
pub fn set_moves(moves: &Moves, all: impl Iterator<Item = (u32, i32, f64)>) {
    lock(moves).1 = 0;
    for (setting, at, value) in all {
        let i = queue_of(moves, setting).1;
        lock(&lock(moves).0[i]).1.push((at, value));
    }
}

/// No note is played, and those that the plug-in plays go nowhere.
pub fn no_notes() -> Held<EventList, ()> {
    unsafe extern "system" fn count(_: *mut c_void) -> i32 {
        0
    }
    unsafe extern "system" fn get(_: *mut c_void, _: i32, _: *mut c_void) -> Status {
        INVALID
    }
    unsafe extern "system" fn add(_: *mut c_void, _: *mut c_void) -> Status {
        OK
    }
    static FUNCTIONS: EventList = EventList { unknown: Ours::<EventList, ()>::UNKNOWN, count, get, add };
    Ours::held(&FUNCTIONS, &[EVENT_LIST], ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_carries_what_was_put_in_it() {
        let host = host();
        let mut at = std::ptr::null_mut();
        // SAFETY: the objects above, called as a plug-in does.
        unsafe {
            let f = &**host.at().cast::<*const HostApplication>();
            assert_eq!((f.create)(host.at(), &COMPONENT, &COMPONENT, &mut at), NO_INTERFACE);
            assert_eq!((f.create)(host.at(), &MESSAGE, &MESSAGE, &mut at), OK);
            let m = Com::<Message>::own(at).unwrap();
            (m.f().set_id)(m.at(), c"meters".as_ptr());
            assert_eq!(CStr::from_ptr((m.f().id)(m.at())), c"meters");
            let list = (m.f().attributes)(m.at());
            let a = &**list.cast::<*const Attributes>();
            assert_eq!((a.set_int)(list, c"n".as_ptr(), -7), OK);
            assert_eq!((a.set_binary)(list, c"b".as_ptr(), [1u8, 2, 3].as_ptr().cast(), 3), OK);
            assert_eq!((a.set_string)(list, c"t".as_ptr(), wide_to::<8>("héé").as_ptr()), OK);
            let (mut n, mut x, mut data, mut size, mut text) = (0, 0.0, std::ptr::null(), 0, [9u16; 3]);
            assert_eq!((a.get_int)(list, c"n".as_ptr(), &mut n), OK);
            assert_eq!((a.get_float)(list, c"n".as_ptr(), &mut x), FALSE, "another kind");
            assert_eq!((a.get_binary)(list, c"b".as_ptr(), &mut data, &mut size), OK);
            assert_eq!((a.get_string)(list, c"t".as_ptr(), text.as_mut_ptr(), 6), OK);
            assert_eq!((n, std::slice::from_raw_parts(data.cast::<u8>(), size as usize), wide_in(&text)), (-7, &[1u8, 2, 3][..], "hé".into()));
        }
    }

    #[test]
    fn what_is_done_by_hand_is_told_and_echoes_are_not() {
        let asked = Arc::<Asked>::default();
        asked.hands.watch(true);
        let h = handler(asked.clone());
        // SAFETY: the objects above, called as a plug-in does.
        unsafe {
            let first = Com::<Handler>::own({
                ((**h.at().cast::<*const Unknown>()).add_ref)(h.at());
                h.at()
            }).unwrap();
            let more = first.query::<Handler2>(&HANDLER_2).unwrap();
            assert!(more.at() != first.at() && first.query::<Unknown>(&STREAM).is_none());
            asked.told.store(true, Ordering::Release);
            assert_eq!(((first.f().perform_edit)(first.at(), 3, 0.5), (more.f().set_dirty)(more.at(), 1)), (OK, OK));
            assert!(asked.hands.said().is_empty() && asked.hands.asides().is_empty());
            asked.told.store(false, Ordering::Release);
            (first.f().begin_edit)(first.at(), 3);
            (first.f().perform_edit)(first.at(), 3, 0.5);
            (first.f().end_edit)(first.at(), 3);
            (more.f().set_dirty)(more.at(), 1);
            (first.f().restart)(first.at(), LATENCY_CHANGED);
        }
        assert_eq!((asked.hands.said().len(), asked.hands.asides()), (4, vec![(3, 0.5)]));
        assert!(asked.restart.load(Ordering::Acquire));
    }

    #[test]
    fn a_stream_is_written_then_read() {
        let s = stream(Vec::new());
        // SAFETY: the object above, called as a plug-in does.
        unsafe {
            let f = &**s.at().cast::<*const Stream>();
            let (mut n, mut place, mut bytes) = (0, 0, [0u8; 8]);
            assert_eq!((f.write)(s.at(), b"hello".as_ptr().cast_mut().cast(), 5, &mut n), OK);
            assert_eq!((f.seek)(s.at(), -4, 2, &mut place), OK);
            assert_eq!((f.read)(s.at(), bytes.as_mut_ptr().cast(), 8, &mut n), OK);
            assert_eq!((n, place, &bytes[..4]), (4, 1, &b"ello"[..]));
            assert_eq!((f.seek)(s.at(), -1, 0, &mut place), INVALID);
            assert_eq!((f.seek)(s.at(), i64::MAX, 2, &mut place), INVALID);
        }
    }

    #[test]
    fn moves_are_kept_by_setting_and_used_again() {
        let c = changes();
        for _ in 0..2 {
            set_moves(&c, [(3, 0, 0.5), (9, 0, 1.0), (3, 32, 0.75)].into_iter());
            // SAFETY: the objects above, called as a plug-in does.
            unsafe {
                let f = &**c.at().cast::<*const Changes>();
                assert_eq!((f.count)(c.at()), 2);
                let q = (f.queue)(c.at(), 0);
                let of = &**q.cast::<*const ValueQueue>();
                let (mut at, mut v) = (0, 0.0);
                assert_eq!(((of.param)(q), (of.count)(q), (of.point)(q, 1, &mut at, &mut v), at, v), (3, 2, OK, 32, 0.75));
                assert_eq!((of.point)(q, 2, &mut at, &mut v), INVALID);
                assert!((f.queue)(c.at(), 2).is_null());
            }
        }
    }
}
