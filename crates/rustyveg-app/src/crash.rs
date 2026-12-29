//! When Rustyveg crashes: a report for the developers, a message for the user.
//!
//! A release build has no console: without this, a crash closes the window without a word and
//! nobody can tell why. Each panic, a window that cannot open and each exception of native
//! code that nothing handles (a graphics driver, an overlay injected into every program…) is
//! written to `%APPDATA%\Rustyveg\crash-report.txt`: the first one of a run replaces the report
//! of an earlier run, the next ones are added after it. The report starts with what is known of
//! the machine: Windows version, language, the graphics card of the window and that of the
//! rendering, the audio device ([`note`]).
//!
//! When the crash ends the program, a message says so, says where the report is and offers to
//! open it. Automated checks (`RUSTYVEG_CAPTURE`) get the report, next to their capture, but no
//! message.
//!
//! A frozen interface is reported too: a watchdog thread asks Windows whether the window still
//! answers (the test behind "is not responding", 5 seconds without reading its messages). If
//! not, the report gets the steps of the start-up reached so far ([`step`]), whether the frozen
//! frame is in Rustyveg's own code ([`frame`]) and the calls the interface thread is stuck in:
//! module and offset of each, which names a graphics driver, an audio driver or an overlay.
//! Windows then closes the program without letting it speak: at the next start, a message
//! offers to open the report.
//!
//! `RUSTYVEG_CRASH_TEST=panic`, `=exception` or `=freeze` (20 s) crashes on purpose as soon as
//! the window is open, to check all this on a given machine.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rveg_core::i18n;
use rveg_core::tr;

/// Facts about the machine, in the order they were learned.
static NOTES: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());
/// The report of this run is started: the next events are added to it.
static STARTED: AtomicBool = AtomicBool::new(false);
/// A report could be written during this run.
static SAVED: AtomicBool = AtomicBool::new(false);
/// The work that is not saved is kept for the next start ([`crate::autosave`]).
static WORK_KEPT: AtomicBool = AtomicBool::new(false);
/// Start of the program, for the times of [`STEPS`].
static START: OnceLock<Instant> = OnceLock::new();
/// The last steps of the start-up, with their time since the start.
static STEPS: Mutex<Vec<(Duration, &'static str)>> = Mutex::new(Vec::new());
/// Frames of the interface begun and finished.
static FRAMES_BEGUN: AtomicU64 = AtomicU64::new(0);
/// The editor closes ([`leaving`]).
static LEAVING: AtomicBool = AtomicBool::new(false);

/// The interface no longer answers, and it is no failure: its windows are gone, it ends what is under way.
pub fn leaving() {
    LEAVING.store(true, Ordering::SeqCst);
}
static FRAMES_DONE: AtomicU64 = AtomicU64::new(0);

/// Where the report is written. Automated checks have their own, next to their capture: the
/// user must not be told about a crash that is not theirs.
pub fn report_path() -> PathBuf {
    if let Some(capture) = std::env::var_os("RUSTYVEG_CAPTURE").filter(|c| !c.is_empty()) {
        return PathBuf::from(capture).with_extension("crash.txt");
    }
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("crash-report.txt")
}

/// The report of the previous runs was offered to the user up to this file's date.
fn seen_path() -> PathBuf {
    report_path().with_file_name("crash-report.seen")
}

/// Whether work not saved is kept: the message of a crash says so.
pub fn work_kept(kept: bool) {
    WORK_KEPT.store(kept, Ordering::SeqCst);
}

/// Remembers a fact about this machine for a report (`Display`, `Audio`…); the same key
/// again replaces it.
pub fn note(key: &'static str, value: impl Into<String>) {
    let value = value.into();
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    match notes.iter_mut().find(|(k, _)| *k == key) {
        Some(n) => n.1 = value,
        None => notes.push((key, value)),
    }
}

/// A step of the start-up is reached (for a report about a frozen interface).
pub fn step(what: &'static str) {
    let at = START.get_or_init(Instant::now).elapsed();
    let mut steps = STEPS.lock().unwrap_or_else(|e| e.into_inner());
    if steps.len() >= 40 {
        steps.remove(0);
    }
    steps.push((at, what));
}

/// A frame of the interface begins; it ends when the guard goes.
pub fn frame() -> FrameGuard {
    if FRAMES_BEGUN.fetch_add(1, Ordering::SeqCst) == 0 {
        step("first frame begun");
    }
    FrameGuard
}

pub struct FrameGuard;

impl Drop for FrameGuard {
    fn drop(&mut self) {
        if FRAMES_DONE.fetch_add(1, Ordering::SeqCst) == 0 {
            step("first frame finished");
        }
    }
}

/// A report written by an earlier run and never shown (a frozen interface that Windows
/// closed): offers to open it. Before [`install`].
pub fn offer_last_report() {
    if std::env::var_os("RUSTYVEG_CAPTURE").is_some() || !is_new(&report_path(), &seen_path()) {
        return;
    }
    let text = format!(
        "{}\n\n{}\n{}\n\n{}",
        tr!("Last time, Rustyveg stopped answering or closed because of an error."),
        tr!("A report was saved here:"),
        report_path().display(),
        tr!("Open it? Attached to a bug report on GitHub, it helps fix the problem.")
    );
    mark_seen();
    if ask(&text, true) {
        let _ = std::process::Command::new("explorer.exe").arg(report_path()).spawn();
    }
}

/// A report with something in it, written after the last one offered.
fn is_new(report: &Path, seen: &Path) -> bool {
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let written = std::fs::metadata(report).is_ok_and(|m| m.len() > 0);
    written && modified(report).is_some_and(|r| modified(seen).is_none_or(|s| s < r))
}

fn mark_seen() {
    mark(&seen_path());
}

/// Its date is what counts. Not empty: Windows keeps the date of an empty file emptied again,
/// and the same report would be offered at every start.
fn mark(seen: &Path) {
    let _ = std::fs::write(seen, b"seen\n");
}

/// Writes a report for each panic and for each native exception left unhandled, and starts the
/// watchdog of the interface. In `main`, once the language is chosen, on the thread of the
/// interface.
pub fn install() {
    step("crash handling ready");
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str)).unwrap_or("(no message)");
        let place = info.location().map_or_else(|| "an unknown place".to_owned(), |l| l.to_string());
        let thread = std::thread::current();
        let backtrace = std::backtrace::Backtrace::force_capture();
        record(&format!("Panic on thread '{}' at {place}:\n{message}\n\nBacktrace:\n{backtrace}", thread.name().unwrap_or("unnamed")));
        previous(info);
    }));
    #[cfg(windows)]
    native::install();
}

/// How the program ends.
pub enum Fatal {
    /// A panic or an exception: the report says which.
    Crashed,
    /// The window (and its graphics) could not open.
    NoWindow(String),
}

/// The program ends: tells the user, offers to open the report.
pub fn fatal(how: Fatal) {
    if let Fatal::NoWindow(error) = &how {
        record(&format!("The window could not open: {error}"));
    }
    if std::env::var_os("RUSTYVEG_CAPTURE").is_some() {
        return;
    }
    let mut text = match &how {
        Fatal::Crashed => tr!("Rustyveg ran into an error and has to close.").to_owned(),
        Fatal::NoWindow(error) => format!("{}\n\n{}", tr!("Rustyveg could not open its window: {error}", error = error), tr!("Updating the graphics card driver often fixes this.")),
    };
    if WORK_KEPT.load(Ordering::SeqCst) {
        text = format!("{text}\n\n{}", tr!("What was not saved has been kept: it is offered at the next start."));
    }
    let saved = SAVED.load(Ordering::SeqCst);
    let path = report_path();
    if saved {
        text = format!("{text}\n\n{}\n{}\n\n{}", tr!("A report was saved here:"), path.display(), tr!("Open it? Attached to a bug report on GitHub, it helps fix the problem."));
    }
    let open = ask(&text, saved);
    if saved {
        mark_seen();
    }
    if open {
        let _ = std::process::Command::new("explorer.exe").arg(&path).spawn();
    }
}

/// Crashes on purpose if `RUSTYVEG_CRASH_TEST` asks for it.
pub fn test_from_env() {
    match std::env::var("RUSTYVEG_CRASH_TEST").as_deref() {
        Ok("panic") => panic!("crash test (RUSTYVEG_CRASH_TEST=panic)"),
        Ok("freeze") => std::thread::sleep(Duration::from_secs(20)),
        #[cfg(windows)]
        Ok("exception") => native::raise_test_exception(),
        _ => {}
    }
}

/// Adds an event to the report of this run, which starts it if needed.
fn record(event: &str) {
    let first = !STARTED.swap(true, Ordering::SeqCst);
    let path = report_path();
    let mut text = if first { header() } else { String::new() };
    let _ = write!(text, "\n--- {}\n{event}\n", now());
    let written = (|| {
        std::fs::create_dir_all(path.parent()?).ok()?;
        let mut file = if first { std::fs::File::create(&path).ok()? } else { std::fs::OpenOptions::new().append(true).open(&path).ok()? };
        file.write_all(text.as_bytes()).ok()
    })();
    if written.is_some() {
        SAVED.store(true, Ordering::SeqCst);
    }
}

/// What is known of the machine. `try_lock`: an exception can come while the notes are
/// being changed.
fn header() -> String {
    let mut s = format!("Rustyveg {} crash report\n", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(s, "Windows: {} ({})", windows_version(), std::env::consts::ARCH);
    let _ = writeln!(s, "Language: {}", i18n::language().code());
    if let Ok(notes) = NOTES.try_lock() {
        for (key, value) in notes.iter() {
            let _ = writeln!(s, "{key}: {value}");
        }
    }
    s
}

/// A frozen interface, as the report tells it. `stack`: the calls of the interface thread,
/// innermost first, each with its module and the offset in it.
pub fn describe_freeze(seconds: u64, frames: (u64, u64), steps: &[(Duration, &str)], stack: &[(usize, Option<(String, usize)>)]) -> String {
    let mut s = format!("The interface has not answered for {seconds} s (Windows offers to close Rustyveg).\n");
    let (begun, done) = frames;
    let _ = writeln!(
        s,
        "Frames: {begun} begun, {done} finished: {}",
        if begun > done { "stuck in Rustyveg's own code for the frame" } else { "stuck outside the frame's code (start-up, showing the frame on screen, graphics driver)" }
    );
    let _ = writeln!(s, "Steps (seconds since the start):");
    for (at, what) in steps {
        let _ = writeln!(s, "  {:7.2} {what}", at.as_secs_f64());
    }
    let _ = writeln!(s, "Interface thread, innermost call first:");
    if stack.is_empty() {
        let _ = writeln!(s, "  (unavailable)");
    }
    for (address, module) in stack {
        match module {
            Some((file, offset)) => {
                let _ = writeln!(s, "  0x{address:016X} = {file} + 0x{offset:X}");
            }
            None => {
                let _ = writeln!(s, "  0x{address:016X}");
            }
        }
    }
    s
}

/// Name of a Windows exception code, for the report.
pub fn exception_name(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "access violation",
        0xC000_0006 => "in-page error",
        0xC000_001D => "illegal instruction",
        0xC000_0094 => "integer division by zero",
        0xC000_0096 => "privileged instruction",
        0xC000_00FD => "stack overflow",
        0xC000_0374 => "heap corruption",
        0xC000_0409 => "stack buffer overrun",
        0x8000_0003 => "breakpoint",
        0xE06D_7363 => "C++ exception",
        TEST_EXCEPTION => "crash test (RUSTYVEG_CRASH_TEST=exception)",
        _ => "unknown exception",
    }
}

/// Code of the exception of `RUSTYVEG_CRASH_TEST=exception`.
const TEST_EXCEPTION: u32 = 0xE052_5654;

/// One exception, as the report tells it. `module`: file of the code at `address`, and the
/// offset of `address` in it; `info`: the exception's parameters (for an access violation,
/// the kind of access and the address).
pub fn describe_exception(code: u32, address: usize, module: Option<(&str, usize)>, info: &[usize], thread: &str) -> String {
    let mut s = format!("Exception 0x{code:08X} ({}", exception_name(code));
    if code == 0xC000_0005 && info.len() >= 2 {
        let access = match info[0] {
            0 => "reading",
            1 => "writing",
            8 => "executing",
            _ => "accessing",
        };
        let _ = write!(s, ": {access} address 0x{:016X}", info[1]);
    }
    let _ = write!(s, ")\nat 0x{address:016X}");
    if let Some((file, offset)) = module {
        let _ = write!(s, " = {file} + 0x{offset:X}");
    }
    let _ = write!(s, "\non thread '{thread}'");
    s
}

/// Asks the user; `yes_no`: Yes and No buttons, else OK. True for Yes.
fn ask(text: &str, yes_no: bool) -> bool {
    #[cfg(windows)]
    {
        native::message_box(text, yes_no)
    }
    #[cfg(not(windows))]
    {
        let _ = yes_no;
        eprintln!("{text}");
        false
    }
}

#[cfg(windows)]
fn windows_version() -> String {
    native::windows_version()
}

#[cfg(not(windows))]
fn windows_version() -> String {
    "not Windows".to_owned()
}

/// The local time (`2026-12-22 14:05:03`).
#[cfg(windows)]
pub fn now() -> String {
    native::local_time()
}

#[cfg(not(windows))]
pub fn now() -> String {
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format!("{seconds} s after 1970")
}

#[cfg(windows)]
mod native {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        next: *const ExceptionRecord,
        address: *mut c_void,
        count: u32,
        info: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        record: *const ExceptionRecord,
        context: *const c_void,
    }

    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        weekday: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }

    type Filter = unsafe extern "system" fn(*const ExceptionPointers) -> i32;

    type EnumProc = unsafe extern "system" fn(*mut c_void, isize) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetUnhandledExceptionFilter(filter: Option<Filter>) -> Option<Filter>;
        safe fn GetCurrentThreadId() -> u32;
        fn OpenThread(access: u32, inherit: i32, id: u32) -> *mut c_void;
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
        fn SuspendThread(thread: *mut c_void) -> u32;
        fn ResumeThread(thread: *mut c_void) -> u32;
        #[cfg(target_arch = "x86_64")]
        fn GetThreadContext(thread: *mut c_void, context: *mut Context) -> i32;
        #[cfg(target_arch = "x86_64")]
        fn RtlLookupFunctionEntry(pc: u64, image_base: *mut u64, history: *mut c_void) -> *mut c_void;
        #[cfg(target_arch = "x86_64")]
        fn RtlVirtualUnwind(kind: u32, image_base: u64, pc: u64, entry: *mut c_void, context: *mut Context, data: *mut *mut c_void, frame: *mut u64, pointers: *mut c_void) -> *mut c_void;
        fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
        fn GetLocalTime(time: *mut SystemTime);
        fn RaiseException(code: u32, flags: u32, count: u32, arguments: *const usize);
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(owner: *mut c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
        fn EnumThreadWindows(thread: u32, callback: EnumProc, param: isize) -> i32;
        fn IsWindowVisible(window: *mut c_void) -> i32;
        fn IsHungAppWindow(window: *mut c_void) -> i32;
    }

    /// The registers of a thread (x64 `CONTEXT`), read as bytes at their offsets.
    #[cfg(target_arch = "x86_64")]
    #[repr(C, align(16))]
    struct Context([u8; 1232]);

    #[cfg(target_arch = "x86_64")]
    impl Context {
        const FLAGS: usize = 0x30;
        const RSP: usize = 0x98;
        const RIP: usize = 0xF8;
        /// CONTEXT_AMD64 | CONTROL | INTEGER | FLOATING_POINT: what unwinding needs.
        const FULL: u32 = 0x0010_000B;

        fn get(&self, at: usize) -> u64 {
            u64::from_le_bytes(self.0[at..at + 8].try_into().expect("8 bytes"))
        }

        fn set(&mut self, at: usize, v: u64) {
            self.0[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }
    }

    /// The interface thread, for the watchdog: id, handle, stack bounds.
    struct Watched {
        id: u32,
        thread: usize,
        stack: (usize, usize),
    }

    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    const STACK_OVERFLOW: u32 = 0xC000_00FD;
    const MODULE_FROM_ADDRESS: u32 = 0x4;
    const MODULE_UNCHANGED_REFCOUNT: u32 = 0x2;
    const MB_OK: u32 = 0x0;
    const MB_YESNO: u32 = 0x4;
    const MB_ICONERROR: u32 = 0x10;
    const MB_SETFOREGROUND: u32 = 0x1_0000;
    const MB_TOPMOST: u32 = 0x4_0000;
    const IDYES: i32 = 6;

    /// A crash while handling a crash: leave it to Windows.
    static BUSY: AtomicBool = AtomicBool::new(false);

    pub fn install() {
        // SAFETY: `on_exception` has the signature of a filter and lives as long as the program.
        unsafe {
            SetUnhandledExceptionFilter(Some(on_exception));
        }
        // SAFETY: plain calls about the current thread; the handle lives as long as the program.
        let watched = unsafe {
            const SUSPEND_RESUME: u32 = 0x2;
            const GET_CONTEXT: u32 = 0x8;
            const QUERY_INFORMATION: u32 = 0x40;
            let id = GetCurrentThreadId();
            let (mut low, mut high) = (0, 0);
            GetCurrentThreadStackLimits(&mut low, &mut high);
            Watched { id, thread: OpenThread(SUSPEND_RESUME | GET_CONTEXT | QUERY_INFORMATION, 0, id) as usize, stack: (low, high) }
        };
        let _ = std::thread::Builder::new().name("watchdog".into()).spawn(move || watch(watched));
    }

    /// Every second: does the window still answer? Reports a freeze when it begins, then twice
    /// more if it lasts, and when it ends.
    fn watch(w: Watched) {
        /// Seconds it may take to close.
        const TO_LEAVE: u32 = 30;
        let mut frozen: Option<(std::time::Instant, u32)> = None;
        let mut leaving = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            if super::LEAVING.load(Ordering::SeqCst) && leaving < TO_LEAVE {
                leaving += 1;
                continue;
            }
            let Some(window) = window_of(w.id) else { continue };
            // SAFETY: a window of this process; the function only reads its state.
            let hung = unsafe { IsHungAppWindow(window as *mut c_void) } != 0;
            match (hung, frozen) {
                (true, None) => {
                    report_freeze(&w, 5);
                    frozen = Some((std::time::Instant::now(), 1));
                }
                (true, Some((since, n))) if n < 3 && since.elapsed().as_secs() >= 10 * n as u64 => {
                    report_freeze(&w, 5 + since.elapsed().as_secs());
                    frozen = Some((since, n + 1));
                }
                (false, Some((since, _))) => {
                    super::record(&format!("The interface answered again, after about {} s.", 5 + since.elapsed().as_secs()));
                    frozen = None;
                }
                _ => {}
            }
        }
    }

    fn report_freeze(w: &Watched, seconds: u64) {
        let stack: Vec<_> = stack_of(w).into_iter().map(|a| (a, module_of(a as *const c_void))).collect();
        let steps = super::STEPS.lock().map(|s| s.clone()).unwrap_or_default();
        let frames = (super::FRAMES_BEGUN.load(Ordering::SeqCst), super::FRAMES_DONE.load(Ordering::SeqCst));
        super::record(&super::describe_freeze(seconds, frames, &steps, &stack));
    }

    /// A window of the interface thread, the visible one if there is one.
    fn window_of(thread: u32) -> Option<usize> {
        unsafe extern "system" fn each(window: *mut c_void, found: isize) -> i32 {
            // SAFETY: `found` is the `(visible, any)` pair given to EnumThreadWindows below.
            let found = unsafe { &mut *(found as *mut (usize, usize)) };
            found.1 = window as usize;
            // SAFETY: a window handle given by Windows.
            if unsafe { IsWindowVisible(window) } != 0 {
                found.0 = window as usize;
                return 0;
            }
            1
        }
        let mut found = (0usize, 0usize);
        // SAFETY: `found` outlives the enumeration, which calls `each` before returning.
        unsafe { EnumThreadWindows(thread, each, &mut found as *mut _ as isize) };
        [found.0, found.1].into_iter().find(|&w| w != 0)
    }

    /// Return addresses of the calls the interface thread is in, innermost first. The thread is
    /// suspended meanwhile: nothing here may allocate (the thread may hold the heap's lock).
    #[cfg(target_arch = "x86_64")]
    fn stack_of(w: &Watched) -> Vec<usize> {
        let thread = w.thread as *mut c_void;
        let mut frames = [0usize; 48];
        let mut n = 0;
        let mut context = Context([0; 1232]);
        context.0[Context::FLAGS..Context::FLAGS + 4].copy_from_slice(&Context::FULL.to_le_bytes());
        // SAFETY: a handle with the rights to suspend and read the thread. While it is
        // suspended, only its stack (within its bounds) and the unwinding tables are read.
        unsafe {
            if thread.is_null() || SuspendThread(thread) == u32::MAX {
                return Vec::new();
            }
            if GetThreadContext(thread, &mut context) != 0 {
                while n < frames.len() {
                    let pc = context.get(Context::RIP);
                    if pc == 0 {
                        break;
                    }
                    frames[n] = pc as usize;
                    n += 1;
                    let mut base = 0u64;
                    let entry = RtlLookupFunctionEntry(pc, &mut base, std::ptr::null_mut());
                    if entry.is_null() {
                        // A leaf function: the return address is on top of the stack.
                        let sp = context.get(Context::RSP) as usize;
                        if sp < w.stack.0 || sp + 8 > w.stack.1 {
                            break;
                        }
                        context.set(Context::RIP, std::ptr::read(sp as *const u64));
                        context.set(Context::RSP, sp as u64 + 8);
                    } else {
                        let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
                        RtlVirtualUnwind(0, base, pc, entry, &mut context, &mut data, &mut frame, std::ptr::null_mut());
                    }
                    let sp = context.get(Context::RSP) as usize;
                    if sp < w.stack.0 || sp >= w.stack.1 {
                        break;
                    }
                }
            }
            ResumeThread(thread);
        }
        frames[..n].to_vec()
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn stack_of(_: &Watched) -> Vec<usize> {
        Vec::new()
    }

    /// Called by Windows for an exception nothing handles, just before the process ends.
    /// Windows then goes on as without it (error reporting, event log).
    unsafe extern "system" fn on_exception(pointers: *const ExceptionPointers) -> i32 {
        if BUSY.swap(true, Ordering::SeqCst) || pointers.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: Windows passes the filter a valid description of the exception.
        let Some(record) = (unsafe { (*pointers).record.as_ref() }) else { return EXCEPTION_CONTINUE_SEARCH };
        let module = module_of(record.address);
        let info = &record.info[..(record.count as usize).min(record.info.len())];
        let thread = std::thread::current();
        let text = super::describe_exception(record.code, record.address as usize, module.as_ref().map(|(f, o)| (f.as_str(), *o)), info, thread.name().unwrap_or("unnamed"));
        super::record(&text);
        // Little stack is left after a stack overflow: no message.
        if record.code != STACK_OVERFLOW {
            super::fatal(super::Fatal::Crashed);
        }
        EXCEPTION_CONTINUE_SEARCH
    }

    /// File of the module (exe or DLL) that holds `address`, and the offset in it.
    fn module_of(address: *const c_void) -> Option<(String, usize)> {
        let mut module = std::ptr::null_mut();
        // SAFETY: the flags ask for the module that holds an address, without keeping it
        // loaded; `name` is a buffer of the given size.
        unsafe {
            if GetModuleHandleExW(MODULE_FROM_ADDRESS | MODULE_UNCHANGED_REFCOUNT, address, &mut module) == 0 {
                return None;
            }
            let mut name = [0u16; 520];
            let n = GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) as usize;
            Some((String::from_utf16_lossy(&name[..n.min(name.len())]), (address as usize).wrapping_sub(module as usize)))
        }
    }

    pub fn raise_test_exception() {
        // SAFETY: no argument; nothing handles this code, which ends the program.
        unsafe { RaiseException(super::TEST_EXCEPTION, 0, 0, std::ptr::null()) }
    }

    pub fn message_box(text: &str, yes_no: bool) -> bool {
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (text, caption) = (wide(text), wide("Rustyveg"));
        let buttons = if yes_no { MB_YESNO } else { MB_OK };
        // SAFETY: both strings end with a zero and outlive the call.
        let answer = unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), buttons | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST) };
        answer == IDYES
    }

    pub fn windows_version() -> String {
        let mut info = OsVersionInfo { size: std::mem::size_of::<OsVersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, service_pack: [0; 128] };
        // SAFETY: `info` is the structure the function fills, with its size set.
        if unsafe { RtlGetVersion(&mut info) } != 0 {
            return "unknown".to_owned();
        }
        // Windows 11 still says 10.0: builds 22000 and later are Windows 11.
        let name = if info.major == 10 && info.build >= 22000 { "11" } else { "10 or older" };
        format!("{name} ({}.{}.{})", info.major, info.minor, info.build)
    }

    pub fn local_time() -> String {
        let mut t = SystemTime { year: 0, month: 0, weekday: 0, day: 0, hour: 0, minute: 0, second: 0, milliseconds: 0 };
        // SAFETY: `t` is the structure the function fills.
        unsafe { GetLocalTime(&mut t) };
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_is_offered_once() {
        let dir = std::env::temp_dir().join(format!("rveg-crash-seen-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (report, seen) = (dir.join("report.txt"), dir.join("seen"));
        let wait = || std::thread::sleep(Duration::from_millis(30));
        assert!(!is_new(&report, &seen));
        std::fs::write(&report, b"").unwrap();
        assert!(!is_new(&report, &seen), "nothing to read");
        // Left by an earlier version: an empty file.
        std::fs::write(&seen, b"").unwrap();
        for _ in 0..2 {
            wait();
            std::fs::write(&report, b"stuck").unwrap();
            assert!(is_new(&report, &seen));
            wait();
            mark(&seen);
            assert!(!is_new(&report, &seen));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_access_violation_names_the_module_and_the_address() {
        let text = describe_exception(0xC000_0005, 0x7FFB_1234_5678, Some((r"C:\Windows\System32\nvwgf2umx.dll", 0x12_3456)), &[0, 0x10], "main");
        assert!(text.starts_with("Exception 0xC0000005 (access violation: reading address 0x0000000000000010)"), "{text}");
        assert!(text.contains(r"= C:\Windows\System32\nvwgf2umx.dll + 0x123456"), "{text}");
        assert!(text.ends_with("on thread 'main'"), "{text}");
    }

    #[test]
    fn an_unknown_exception_still_has_its_code() {
        let text = describe_exception(0xDEAD_BEEF, 0x1000, None, &[], "gpu-open");
        assert!(text.starts_with("Exception 0xDEADBEEF (unknown exception)\nat 0x0000000000001000\n"), "{text}");
        assert_eq!(exception_name(0xC000_00FD), "stack overflow");
    }

    #[test]
    fn a_freeze_tells_the_steps_the_frame_and_the_calls() {
        let steps = [(Duration::from_millis(10), "crash handling ready"), (Duration::from_millis(1250), "audio output opened")];
        let stack = [(0x7FFB_0000_1000, Some((r"C:\Windows\System32\AudioSes.dll".to_owned(), 0x1000))), (0x1234, None)];
        let text = describe_freeze(5, (1, 0), &steps, &stack);
        assert!(text.starts_with("The interface has not answered for 5 s"), "{text}");
        assert!(text.contains("Frames: 1 begun, 0 finished: stuck in Rustyveg's own code"), "{text}");
        assert!(text.contains("     1.25 audio output opened\n"), "{text}");
        assert!(text.contains(r"  0x00007FFB00001000 = C:\Windows\System32\AudioSes.dll + 0x1000"), "{text}");
        assert!(text.ends_with("  0x0000000000001234\n"), "{text}");
        assert!(describe_freeze(9, (3, 3), &[], &[]).contains("stuck outside the frame's code"));
    }

    #[test]
    fn notes_keep_their_order_and_replace_their_value() {
        note("Test A", "1");
        note("Test B", "2");
        note("Test A", "3");
        let notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
        let ours: Vec<_> = notes.iter().filter(|(k, _)| k.starts_with("Test ")).collect();
        assert_eq!(ours, [&("Test A", "3".to_owned()), &("Test B", "2".to_owned())]);
    }
}
