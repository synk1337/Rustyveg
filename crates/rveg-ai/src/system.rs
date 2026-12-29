//! What the engine asks of the system for itself, beside what every program of ours does
//! ([`rveg_core::program`]): to go after the others on the graphics card.

pub use rveg_core::program::*;

/// The graphics card serves the other programs first, a game or the editor; with `yes`, the engine
/// only has what they all leave.
#[cfg(windows)]
pub fn give_way(yes: bool) {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
    }
    const IDLE: i32 = 0;
    const BELOW_NORMAL: i32 = 1;
    let Some(set) = Library::of_windows("gdi32.dll").ok().and_then(|l| l.function(c"D3DKMTSetProcessSchedulingPriorityClass")) else { return };
    // SAFETY: a function of the graphics kernel, of this shape since Windows Vista; numbers only.
    unsafe {
        let set: unsafe extern "system" fn(*mut c_void, i32) -> i32 = std::mem::transmute(set);
        set(GetCurrentProcess(), if yes { IDLE } else { BELOW_NORMAL });
    }
}

#[cfg(not(windows))]
pub fn give_way(_: bool) {}
