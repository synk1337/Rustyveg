//! Programs of our own, run beside the editor: whatever a library of others does in one of them, the edit
//! goes on. The editor starts itself that way, talks to it through pipes ([`hidden`]), and the program
//! begins by a few things it asks of the system: to die without a window ([`settle`]), and to keep its end
//! of the pipe out of reach of the libraries ([`way_back`]).

use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
pub use windows::*;

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsHandle;
    use std::path::Path;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetErrorMode(mode: u32) -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
        fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn SetStdHandle(which: u32, handle: *mut c_void) -> i32;
    }

    // The library of C, which prints for the libraries.
    unsafe extern "C" {
        fn _dup2(from: i32, to: i32) -> i32;
        fn _set_abort_behavior(flags: u32, mask: u32) -> u32;
    }

    const DLL_LOAD_DIR: u32 = 0x100;
    const SYSTEM32: u32 = 0x800;

    /// The path as Windows wants it.
    pub fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    /// A program that fails says so in its answer, not in a window.
    pub fn settle() {
        const FAILCRITICALERRORS: u32 = 1;
        const NOGPFAULTERRORBOX: u32 = 2;
        const NOOPENFILEERRORBOX: u32 = 0x8000;
        // SAFETY: numbers only.
        unsafe {
            SetErrorMode(FAILCRITICALERRORS | NOGPFAULTERRORBOX | NOOPENFILEERRORBOX);
            _set_abort_behavior(0, 1 | 4);
        }
    }

    /// The way back to the editor. From then on, what the libraries print goes with the errors: a line
    /// in the middle of a message would spoil it.
    pub fn way_back() -> io::Result<File> {
        let ours = File::from(io::stdout().as_handle().try_clone_to_owned()?);
        const OUTPUT: u32 = -11i32 as u32;
        const ERRORS: u32 = -12i32 as u32;
        // SAFETY: 1 and 2 are the standard output and errors of the library of C, which has its own
        // idea of them; the others ask Windows. Without them, nothing is printed, which is as good.
        unsafe {
            _dup2(2, 1);
            SetStdHandle(OUTPUT, GetStdHandle(ERRORS));
        }
        Ok(ours)
    }

    /// Ends the program at once: its libraries could wait for a graphics card that no longer answers.
    pub fn leave(code: u32) -> ! {
        // SAFETY: this very program, which has nothing left to write.
        unsafe { TerminateProcess(GetCurrentProcess(), code) };
        std::process::exit(code as i32)
    }

    /// A library that stays loaded, found by its whole path; those it needs, beside it or in Windows.
    pub struct Library(*mut c_void);

    impl Library {
        pub fn open(path: &Path) -> io::Result<Library> {
            Library::load(path, DLL_LOAD_DIR | SYSTEM32)
        }

        /// One of those of Windows, by its name.
        pub fn of_windows(name: &str) -> io::Result<Library> {
            Library::load(Path::new(name), SYSTEM32)
        }

        /// A library of others, whose own libraries may also be beside this program or where Windows looks
        /// for them.
        pub fn of_others(path: &Path) -> io::Result<Library> {
            const DEFAULT_DIRS: u32 = 0x1000;
            const ALTERED_SEARCH_PATH: u32 = 8;
            Library::load(path, DLL_LOAD_DIR | DEFAULT_DIRS).or_else(|e| Library::load(path, ALTERED_SEARCH_PATH).map_err(|_| e))
        }

        fn load(path: &Path, flags: u32) -> io::Result<Library> {
            // SAFETY: a zero-terminated path.
            let module = unsafe { LoadLibraryExW(wide(path).as_ptr(), std::ptr::null_mut(), flags) };
            if module.is_null() { Err(io::Error::last_os_error()) } else { Ok(Library(module)) }
        }

        /// The address of one of its functions.
        pub fn function(&self, name: &std::ffi::CStr) -> Option<*mut c_void> {
            // SAFETY: a library that is never unloaded.
            let f = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) };
            (!f.is_null()).then_some(f)
        }
    }
}

#[cfg(not(windows))]
pub use other::*;

#[cfg(not(windows))]
mod other {
    use std::fs::File;
    use std::io;

    pub fn settle() {}

    pub fn way_back() -> io::Result<File> {
        use std::os::fd::AsFd;
        Ok(File::from(io::stdout().as_fd().try_clone_to_owned()?))
    }

    pub fn leave(code: u32) -> ! {
        std::process::exit(code as i32)
    }
}

/// A program without a window, which goes after the editor. `sound`: it is waited for while the sound
/// plays, and goes with it.
pub fn hidden(program: &Path, sound: bool) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x8000;
        c.creation_flags(CREATE_NO_WINDOW | if sound { ABOVE_NORMAL_PRIORITY_CLASS } else { BELOW_NORMAL_PRIORITY_CLASS });
    }
    let _ = sound;
    c
}
