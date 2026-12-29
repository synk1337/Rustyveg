//! The first thread of the program waits for two things at once: what it is asked, and what Windows has for
//! the plug-ins, whose timers and windows live there.

use std::time::Duration;

#[cfg(windows)]
pub use system::menu;
pub use system::{Pump, Waker};

#[cfg(windows)]
mod system {
    use super::Duration;
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::time::Instant;

    #[repr(C)]
    struct Msg {
        window: *mut c_void,
        message: u32,
        w: usize,
        l: isize,
        time: u32,
        point: [i32; 2],
        private: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(security: *mut c_void, manual: i32, set: i32, name: *const u16) -> *mut c_void;
        fn SetEvent(event: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MsgWaitForMultipleObjectsEx(count: u32, handles: *const *mut c_void, ms: u32, what: u32, flags: u32) -> u32;
        fn PeekMessageW(msg: *mut Msg, window: *mut c_void, first: u32, last: u32, remove: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn GetMessageW(msg: *mut Msg, window: *mut c_void, first: u32, last: u32) -> i32;
    }

    /// What a menu does: it deals with the messages itself, until this one.
    pub fn menu(last: u32) {
        // SAFETY: room for a message, where zeros are a value.
        unsafe {
            let mut msg: Msg = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 && msg.message != last {
                DispatchMessageW(&msg);
            }
        }
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn OleInitialize(reserved: *mut c_void) -> i32;
    }

    struct Event(*mut c_void);

    // SAFETY: a handle, which every thread may use.
    unsafe impl Send for Event {}
    unsafe impl Sync for Event {}

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: made in `Pump::new`, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Wakes the first thread up.
    #[derive(Clone)]
    pub struct Waker(Arc<Event>);

    impl Waker {
        pub fn wake(&self) {
            // SAFETY: open as long as someone has it.
            unsafe { SetEvent(self.0.0) };
        }
    }

    pub struct Pump(Waker);

    impl Pump {
        pub fn new() -> Pump {
            // SAFETY: once, on the thread of the windows; an event without a name, that goes back to rest by
            // itself.
            unsafe {
                OleInitialize(std::ptr::null_mut());
                Pump(Waker(Arc::new(Event(CreateEventW(std::ptr::null_mut(), 0, 0, std::ptr::null())))))
            }
        }

        pub fn waker(&self) -> Waker {
            self.0.clone()
        }

        /// Waits to be woken up, at most that long, and gives Windows what it has to say meanwhile.
        pub fn wait(&self, most: Duration) {
            const ALL_INPUT: u32 = 0x04FF;
            const INPUT_AVAILABLE: u32 = 4;
            const REMOVE: u32 = 1;
            /// The left, right and middle buttons let go of, the wheel, a key let go of.
            const DONE: [u32; 5] = [0x0202, 0x0205, 0x0208, 0x020A, 0x0101];
            /// It was in a menu, or in a question: something may have been chosen.
            const LONG: Duration = Duration::from_millis(200);
            let ms = most.as_millis().clamp(1, 60_000) as u32;
            // SAFETY: one open handle; a message with room for all of it, given back as it was received.
            unsafe {
                MsgWaitForMultipleObjectsEx(1, &self.0.0.0, ms, ALL_INPUT, INPUT_AVAILABLE);
                let mut msg: Msg = std::mem::zeroed();
                // A plug-in that never stops talking must not keep the requests waiting.
                for _ in 0..64 {
                    if PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, REMOVE) == 0 {
                        break;
                    }
                    TranslateMessage(&msg);
                    let start = Instant::now();
                    DispatchMessageW(&msg);
                    if DONE.contains(&msg.message) || start.elapsed() > LONG {
                        crate::window::touch();
                    }
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod system {
    use super::Duration;
    use std::sync::{Arc, Condvar, Mutex};

    #[derive(Clone, Default)]
    pub struct Waker(Arc<(Mutex<bool>, Condvar)>);

    impl Waker {
        pub fn wake(&self) {
            *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
            self.0.1.notify_one();
        }
    }

    pub struct Pump(Waker);

    impl Pump {
        pub fn new() -> Pump {
            Pump(Waker::default())
        }

        pub fn waker(&self) -> Waker {
            self.0.clone()
        }

        pub fn wait(&self, most: Duration) {
            let woken = self.0.0.0.lock().unwrap_or_else(|e| e.into_inner());
            let (mut woken, _) = self.0.0.1.wait_timeout_while(woken, most, |w| !*w).unwrap_or_else(|e| e.into_inner());
            *woken = false;
        }
    }
}
