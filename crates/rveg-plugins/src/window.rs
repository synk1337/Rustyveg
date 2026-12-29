//! The windows of the plug-ins: a frame of ours, with what the plug-in draws inside.
//!
//! A frame belongs to the program of the plug-in, not to the editor: tied to it, one that hangs would hold
//! the keyboard and the mouse of the editor. So it is kept above the editor by hand, each time another window
//! comes to the front: over the editor while it or a plug-in is used, right above it otherwise, and gone when
//! it is put away in the taskbar.
//!
//! A plug-in that knows about large screens is told their scale and draws at it. The others draw at 100 %, in
//! a frame that Windows enlarges.

use std::rc::Rc;
use std::time::Duration;

use crate::wire::Key;

pub use system::{Eyes, Frame, prepare, resize, touched};

/// Set for windows that nobody must see: they are far from the screens, and never take the keyboard. Those of
/// the made up plug-ins never are seen either, nor those of the checks of the editor, unless it is [`SEEN`].
pub const UNSEEN: &str = "RUSTYVEG_PLUGIN_UNSEEN";
/// Its value to look at them in a check: in their place, without taking the keyboard.
const SEEN: &str = "seen";

/// While a window is open, what it is asked is looked at that often, whatever it is busy with.
pub const TICK: Duration = Duration::from_millis(16);

/// A check: nothing takes the keyboard.
#[cfg_attr(not(windows), allow(dead_code))]
fn checked() -> bool {
    [UNSEEN, crate::toy::TOY, "RUSTYVEG_CAPTURE"].iter().any(|v| std::env::var_os(v).is_some())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn unseen() -> bool {
    checked() && std::env::var_os(UNSEEN).is_none_or(|v| v != SEEN)
}

/// Why there is nothing to open.
pub const NO_WINDOW: &str = "it has no window";

/// What a plug-in draws in its window. Sizes are in the pixels of the frame.
pub trait Face {
    /// It has a window of its own, that needs no frame.
    fn floats(&self) -> bool {
        false
    }
    /// How much larger than at 100 % it should draw. `false`: it does not know how.
    fn scale(&self, scale: f64) -> bool;
    fn size(&self) -> Option<[i32; 2]>;
    fn can_resize(&self) -> bool;
    /// The nearest size that suits it.
    fn fit(&self, size: [i32; 2]) -> [i32; 2];
    fn resize(&self, size: [i32; 2]);
    /// Draws in this window from now on.
    fn attach(&self, window: isize, title: &str) -> Result<(), String>;
    fn detach(&self);
    /// It closed by itself.
    fn is_gone(&self) -> bool {
        false
    }
}

/// What to open a frame with.
pub struct Wanted<'a> {
    pub title: &'a str,
    /// The window of the editor.
    pub main: isize,
    pub at: Option<[i32; 2]>,
}

/// What to do now and then even when a plug-in keeps the first thread for itself, in a menu for instance.
pub type Beat = fn();

#[cfg(windows)]
mod system {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;

    use super::*;

    type Hwnd = *mut c_void;
    type Procedure = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;
    type Hook = unsafe extern "system" fn(*mut c_void, u32, Hwnd, i32, i32, u32, u32);

    #[repr(C)]
    struct Class {
        size: u32,
        style: u32,
        procedure: Procedure,
        extra: [i32; 2],
        module: *mut c_void,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: *mut c_void,
        menu: *const u16,
        name: *const u16,
        small_icon: *mut c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    impl Rect {
        fn size(self) -> [i32; 2] {
            [self.right - self.left, self.bottom - self.top]
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(class: *const Class) -> u16;
        fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd, menu: *mut c_void, module: *mut c_void, data: *mut c_void) -> Hwnd;
        fn DestroyWindow(window: Hwnd) -> i32;
        fn DefWindowProcW(window: Hwnd, message: u32, w: usize, l: isize) -> isize;
        fn SetWindowLongPtrW(window: Hwnd, index: i32, value: isize) -> isize;
        fn GetWindowLongPtrW(window: Hwnd, index: i32) -> isize;
        fn SetWindowPos(window: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
        fn GetWindowRect(window: Hwnd, rect: *mut Rect) -> i32;
        fn GetClientRect(window: Hwnd, rect: *mut Rect) -> i32;
        fn ShowWindow(window: Hwnd, how: i32) -> i32;
        fn IsWindow(window: Hwnd) -> i32;
        fn IsIconic(window: Hwnd) -> i32;
        fn SetForegroundWindow(window: Hwnd) -> i32;
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindow(window: Hwnd, which: u32) -> Hwnd;
        fn GetClassNameW(window: Hwnd, name: *mut u16, max: i32) -> i32;
        fn GetWindowThreadProcessId(window: Hwnd, process: *mut u32) -> u32;
        fn MonitorFromWindow(window: Hwnd, flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfo) -> i32;
        fn GetDpiForWindow(window: Hwnd) -> u32;
        fn SetThreadDpiAwarenessContext(context: isize) -> isize;
        fn SetProcessDpiAwarenessContext(context: isize) -> i32;
        fn SetTimer(window: Hwnd, id: usize, ms: u32, procedure: *mut c_void) -> usize;
        fn KillTimer(window: Hwnd, id: usize) -> i32;
        fn SetWinEventHook(first: u32, last: u32, module: *mut c_void, hook: Hook, process: u32, thread: u32, flags: u32) -> *mut c_void;
        fn GetKeyState(key: i32) -> i16;
        fn LoadCursorW(module: *mut c_void, name: *const u16) -> *mut c_void;
        fn LoadIconW(module: *mut c_void, name: *const u16) -> *mut c_void;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateSolidBrush(color: u32) -> *mut c_void;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(window: Hwnd, what: u32, value: *const c_void, size: u32) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        safe fn GetCurrentProcessId() -> u32;
    }

    const NO_SIZE: u32 = 0x0001;
    const NO_MOVE: u32 = 0x0002;
    const NO_ZORDER: u32 = 0x0004;
    const NO_ACTIVATE: u32 = 0x0010;
    const NO_OWNER_ZORDER: u32 = 0x0200;
    const TOPMOST: isize = -1;
    const NOT_TOPMOST: isize = -2;

    /// Windows does not enlarge what is drawn: it is told the scale of each screen.
    const PER_SCREEN: isize = -4;
    /// It does: what is drawn is at 100 %.
    const AT_100: isize = -1;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    thread_local! {
        static BEAT: Cell<Option<Beat>> = const { Cell::new(None) };
        static TOUCHED: Cell<bool> = const { Cell::new(false) };
        /// The window that owns the frames, never seen itself: they are not in the taskbar.
        static OWNER: Cell<isize> = const { Cell::new(0) };
        static OPEN: RefCell<Vec<Rc<Inner>>> = const { RefCell::new(Vec::new()) };
    }

    /// Before the first window of the program. `beat` is called while a frame is open, even in the menus of a
    /// plug-in.
    pub fn prepare(beat: Beat) {
        BEAT.set(Some(beat));
        // SAFETY: a number; refused if it was already said, which is as good.
        unsafe { SetProcessDpiAwarenessContext(PER_SCREEN) };
    }

    /// Whether someone let go of a button or of a key since the last time: something may have changed.
    pub fn touched() -> bool {
        TOUCHED.take()
    }

    pub(crate) fn touch() {
        TOUCHED.set(true);
    }

    struct Inner {
        window: Cell<Hwnd>,
        main: isize,
        face: Rc<dyn Face>,
        /// How the plug-in sees the pixels: [`PER_SCREEN`] or [`AT_100`].
        sight: isize,
        /// We change its size ourselves.
        ours: Cell<bool>,
        closing: Cell<bool>,
        keys: RefCell<Vec<Key>>,
    }

    /// How a plug-in sees the pixels.
    #[derive(Clone, Copy)]
    pub struct Eyes(isize);

    impl Eyes {
        pub fn open(self) -> Sight {
            Sight::of(self.0)
        }
    }

    /// As long as it is there, the first thread sees the pixels as a plug-in does.
    pub struct Sight(isize);

    impl Sight {
        fn of(context: isize) -> Sight {
            // SAFETY: one of the known numbers; what was there is put back.
            Sight(unsafe { SetThreadDpiAwarenessContext(context) })
        }
    }

    impl Drop for Sight {
        fn drop(&mut self) {
            // SAFETY: what it gave.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }

    fn rects(window: Hwnd) -> (Rect, [i32; 2]) {
        let (mut all, mut inside) = (Rect::default(), Rect::default());
        // SAFETY: room for each; a window that is gone leaves them empty.
        unsafe {
            GetWindowRect(window, &mut all);
            GetClientRect(window, &mut inside);
        }
        (all, inside.size())
    }

    /// Gives the inside of a frame this size, because the plug-in asks for it.
    pub fn resize(window: isize, [w, h]: [i32; 2]) -> bool {
        let window = window as Hwnd;
        let inner = OPEN.with_borrow(|o| o.iter().find(|i| i.window.get() == window).cloned());
        // SAFETY: a frame of this thread, or nothing.
        if w < 1 || h < 1 || w > 16_384 || h > 16_384 || unsafe { IsWindow(window) } == 0 {
            return false;
        }
        let (all, [iw, ih]) = rects(window);
        let [aw, ah] = all.size();
        let was = inner.as_ref().map(|i| i.ours.replace(true));
        // SAFETY: the same.
        unsafe { SetWindowPos(window, std::ptr::null_mut(), 0, 0, w + aw - iw, h + ah - ih, NO_MOVE | NO_ZORDER | NO_ACTIVATE) };
        if let (Some(i), Some(was)) = (inner, was) {
            i.ours.set(was);
        }
        true
    }

    /// A window of ours, with a plug-in inside.
    pub struct Frame(Rc<Inner>);

    impl Frame {
        pub fn open(face: Rc<dyn Face>, wanted: &Wanted) -> Result<Frame, String> {
            let owner = owner()?;
            let main = wanted.main as Hwnd;
            // SAFETY: a window of another program, or of none: its answers are checked.
            let known = unsafe { IsWindow(main) } != 0;
            let scale = if known { f64::from(unsafe { GetDpiForWindow(main) }) / 96.0 } else { 1.0 }.max(0.5);
            let large = (scale - 1.0).abs() > 0.01;
            let sight = if face.scale(scale) || !large { PER_SCREEN } else { AT_100 };
            let inner = Rc::new(Inner { window: Cell::new(std::ptr::null_mut()), main: if known { wanted.main } else { 0 }, face, sight, ours: Cell::new(true), closing: Cell::new(false), keys: RefCell::default() });
            if inner.face.floats() {
                inner.face.attach(owner as isize, wanted.title)?;
                OPEN.with_borrow_mut(|o| o.push(inner.clone()));
                follow_the_front();
                return Ok(Frame(inner));
            }
            const CAPTION: u32 = 0x00C0_0000;
            const MENU: u32 = 0x0008_0000;
            const CLIP_CHILDREN: u32 = 0x0200_0000;
            const THICK_FRAME: u32 = 0x0004_0000;
            const NEVER_ACTIVE: u32 = 0x0800_0000;
            let hidden = unseen();
            let (mut screen, middle) = place(main, known);
            if hidden {
                screen = Rect { left: -30_000, top: -30_000, right: -20_000, bottom: -20_000 };
            }
            let _sight = Sight::of(sight);
            let resizable = inner.face.can_resize();
            let style = CAPTION | MENU | CLIP_CHILDREN | if resizable { THICK_FRAME } else { 0 };
            let title = wide(wanted.title);
            // SAFETY: a class registered by `owner`, texts that end by a zero; what it holds is kept in `OPEN`
            // until it is destroyed.
            let window = unsafe {
                let window = CreateWindowExW(if checked() { NEVER_ACTIVE } else { 0 }, CLASS.with(|c| c.as_ptr()), title.as_ptr(), style, screen.left, screen.top, 640, 400, owner, std::ptr::null_mut(), GetModuleHandleW(std::ptr::null()), std::ptr::null_mut());
                if window.is_null() {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                let dark = 1i32;
                const DARK_MODE: u32 = 20;
                DwmSetWindowAttribute(window, DARK_MODE, (&raw const dark).cast(), 4);
                SetWindowLongPtrW(window, USER_DATA, Rc::as_ptr(&inner) as isize);
                window
            };
            inner.window.set(window);
            OPEN.with_borrow_mut(|o| o.push(inner.clone()));
            // Dropped from here on, it is closed.
            let frame = Frame(inner);
            let fit = |face: &dyn Face| {
                if let Some(size) = face.size() {
                    resize(window as isize, size);
                }
            };
            fit(&*frame.0.face);
            frame.0.face.attach(window as isize, wanted.title)?;
            // Some only know it once they are there.
            fit(&*frame.0.face);
            {
                // Its place is in the pixels of the screens, whatever it sees itself.
                let _sight = Sight::of(PER_SCREEN);
                let [w, h] = rects(window).0.size();
                let [x, y] = if hidden { [screen.left, screen.top] } else { wanted.at.unwrap_or([middle[0] - w / 2, middle[1] - h / 2]) };
                let within = |x: i32, w: i32, from: i32, to: i32| x.min(to - w).max(from);
                let at = [within(x, w, screen.left, screen.right), within(y, h, screen.top, screen.bottom)];
                // SAFETY: our window.
                unsafe { SetWindowPos(window, std::ptr::null_mut(), at[0], at[1], 0, 0, NO_SIZE | NO_ZORDER | NO_ACTIVATE) };
            }
            const SHOW: i32 = 5;
            const SHOW_WITHOUT_KEYBOARD: i32 = 4;
            // SAFETY: our window.
            unsafe {
                ShowWindow(window, if checked() { SHOW_WITHOUT_KEYBOARD } else { SHOW });
                if !hidden {
                    follow_the_front();
                    if !checked() {
                        SetForegroundWindow(window);
                    }
                    restack(GetForegroundWindow());
                }
            }
            frame.0.ours.set(false);
            Ok(frame)
        }

        /// What the plug-in is asked on the first thread is asked with its own sight.
        pub fn sight(&self) -> Sight {
            self.eyes().open()
        }

        pub fn eyes(&self) -> Eyes {
            Eyes(self.0.sight)
        }

        /// Someone closed it, or it closed itself.
        pub fn is_closing(&self) -> bool {
            self.0.closing.get() || self.0.face.is_gone()
        }

        /// The keys that are for the editor.
        pub fn keys(&self) -> Vec<Key> {
            self.0.keys.take()
        }

        /// Its corner, on the desktop.
        pub fn at(&self) -> Option<[i32; 2]> {
            let _sight = Sight::of(PER_SCREEN);
            let all = rects(self.0.window.get()).0;
            (all.size()[0] > 0 && !unseen()).then_some([all.left, all.top])
        }

        /// To the front, for someone who looks for it.
        pub fn raise(&self) {
            if !checked() && !self.0.window.get().is_null() {
                // SAFETY: our window.
                unsafe { SetForegroundWindow(self.0.window.get()) };
            }
        }
    }

    impl Drop for Frame {
        fn drop(&mut self) {
            let _sight = self.sight();
            self.0.ours.set(true);
            self.0.face.detach();
            let window = self.0.window.replace(std::ptr::null_mut());
            // SAFETY: our window, that nobody uses any more; the editor comes back to the front, or Windows
            // would choose another program.
            unsafe {
                if !window.is_null() {
                    if GetForegroundWindow() == window && self.0.main != 0 {
                        SetForegroundWindow(self.0.main as Hwnd);
                    }
                    SetWindowLongPtrW(window, USER_DATA, 0);
                    DestroyWindow(window);
                }
            }
            let left = OPEN.with_borrow_mut(|o| {
                o.retain(|i| !Rc::ptr_eq(i, &self.0));
                o.len()
            });
            if left == 0 {
                // SAFETY: the timer of our window.
                unsafe { KillTimer(OWNER.get() as Hwnd, 1) };
            }
        }
    }

    const USER_DATA: i32 = -21;

    thread_local! {
        static CLASS: Vec<u16> = wide("Rustyveg plug-in");
    }

    /// The owner of the frames, made the first time; its timer keeps the requests answered.
    fn owner() -> Result<Hwnd, String> {
        let beat = |owner: Hwnd| {
            // SAFETY: our window; setting it again only starts it over.
            unsafe { SetTimer(owner, 1, TICK.as_millis() as u32, std::ptr::null_mut()) };
            owner
        };
        if OWNER.get() != 0 {
            return Ok(beat(OWNER.get() as Hwnd));
        }
        const ARROW: usize = 32_512;
        /// That of the panels of the editor.
        const DARK: u32 = 0x0023_1E1C;
        const POPUP: u32 = 0x8000_0000;
        // SAFETY: a class of this program, whose texts and handles last as long as it does.
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            // The icon of the editor, whose program this is.
            let icon = LoadIconW(module, std::ptr::without_provenance(1));
            let name = CLASS.with(|c| c.as_ptr());
            let class = Class {
                size: size_of::<Class>() as u32,
                style: 0,
                procedure: messages,
                extra: [0; 2],
                module,
                icon,
                cursor: LoadCursorW(std::ptr::null_mut(), std::ptr::without_provenance(ARROW)),
                background: CreateSolidBrush(DARK),
                menu: std::ptr::null(),
                name,
                small_icon: icon,
            };
            RegisterClassExW(&class);
            let owner = CreateWindowExW(0, name, [0u16].as_ptr(), POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), module, std::ptr::null_mut());
            if owner.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            OWNER.set(owner as isize);
            Ok(beat(owner))
        }
    }

    /// The room of the screen of the editor, and its middle.
    fn place(main: Hwnd, known: bool) -> (Rect, [i32; 2]) {
        const PRIMARY: u32 = 1;
        let mut info = MonitorInfo { size: size_of::<MonitorInfo>() as u32, ..MonitorInfo::default() };
        // SAFETY: room for what is written; the main screen if the window is not there.
        unsafe { GetMonitorInfoW(MonitorFromWindow(main, PRIMARY), &mut info) };
        // SAFETY: the same.
        let over = if known && unsafe { IsIconic(main) } == 0 { rects(main).0 } else { info.work };
        (info.work, [(over.left + over.right) / 2, (over.top + over.bottom) / 2])
    }

    // ---- Above the editor -----------------------------------------------------------------------

    fn process_of(window: Hwnd) -> u32 {
        let mut process = 0;
        // SAFETY: room for a number; it stays zero for a window that is gone.
        unsafe { GetWindowThreadProcessId(window, &mut process) };
        process
    }

    /// `front` has just come to the front: each frame goes where it should be.
    fn restack(front: Hwnd) {
        if front.is_null() || unseen() {
            return;
        }
        let mut name = [0u16; 16];
        // SAFETY: room for as many letters.
        let n = unsafe { GetClassNameW(front, name.as_mut_ptr(), name.len() as i32) };
        // A question of the editor, or of the plug-in: it must not be covered.
        let question = String::from_utf16_lossy(&name[..n.max(0) as usize]) == "#32770";
        let by = process_of(front);
        const KEEP: u32 = NO_MOVE | NO_SIZE | NO_ACTIVATE | NO_OWNER_ZORDER;
        const PREVIOUS: u32 = 3;
        const EX_STYLE: i32 = -20;
        const IS_TOPMOST: isize = 8;
        let open: Vec<_> = OPEN.with_borrow(|o| o.iter().filter(|i| i.main != 0 && !i.window.get().is_null()).cloned().collect());
        for i in &open {
            let main = i.main as Hwnd;
            let ours = by == GetCurrentProcessId() || by == process_of(main);
            // SAFETY: our window, put after another one, which may be gone: it stays where it is.
            unsafe {
                if ours && !question {
                    SetWindowPos(i.window.get(), TOPMOST as Hwnd, 0, 0, 0, 0, KEEP);
                    continue;
                }
                // Right above the editor, under what covers it.
                let mut above = GetWindow(main, PREVIOUS);
                while !above.is_null() && open.iter().any(|o| o.window.get() == above) {
                    above = GetWindow(above, PREVIOUS);
                }
                let first = above.is_null() || GetWindowLongPtrW(above, EX_STYLE) & IS_TOPMOST != 0;
                SetWindowPos(i.window.get(), if first { NOT_TOPMOST as Hwnd } else { above }, 0, 0, 0, 0, KEEP);
            }
        }
    }

    /// Asks to be told which window comes to the front, and when the editor is put away.
    fn follow_the_front() {
        thread_local! {
            static ASKED: Cell<bool> = const { Cell::new(false) };
        }
        const FRONT: u32 = 0x0003;
        const AWAY: u32 = 0x0016;
        const BACK: u32 = 0x0017;
        unsafe extern "system" fn told(_: *mut c_void, what: u32, window: Hwnd, _: i32, _: i32, _: u32, _: u32) {
            const HIDE: i32 = 0;
            const SHOW_AS_IT_WAS: i32 = 8;
            if what == FRONT {
                return restack(window);
            }
            let open: Vec<Hwnd> = OPEN.with_borrow(|o| o.iter().filter(|i| i.main == window as isize).map(|i| i.window.get()).collect());
            for w in open {
                // SAFETY: our window.
                unsafe { ShowWindow(w, if what == AWAY { HIDE } else { SHOW_AS_IT_WAS }) };
            }
        }
        if !ASKED.replace(true) {
            // SAFETY: a function of this program, called on this thread, until the program ends.
            unsafe {
                SetWinEventHook(FRONT, FRONT, std::ptr::null_mut(), told, 0, 0, 0);
                SetWinEventHook(AWAY, BACK, std::ptr::null_mut(), told, 0, 0, 0);
            }
        }
    }

    // ---- Messages -------------------------------------------------------------------------------

    /// The frame of a window, held while a message is dealt with.
    fn inner_of(window: Hwnd) -> Option<Rc<Inner>> {
        OPEN.with_borrow(|o| o.iter().find(|i| i.window.get() == window).cloned())
    }

    fn key(code: usize) -> Option<Key> {
        const SHIFT: i32 = 0x10;
        const CTRL: i32 = 0x11;
        const ALT: i32 = 0x12;
        // SAFETY: a number.
        let down = |k: i32| unsafe { GetKeyState(k) } < 0;
        match (code as u8, down(CTRL), down(SHIFT)) {
            _ if down(ALT) => None,
            (b' ', false, false) => Some(Key::Space),
            (b'Z', true, false) => Some(Key::Undo),
            (b'Z', true, true) | (b'Y', true, false) => Some(Key::Redo),
            (b'S', true, false) => Some(Key::Save),
            _ => None,
        }
    }

    /// The nearest size that suits the plug-in, while someone pulls an edge of its frame.
    fn pulled(inner: &Inner, window: Hwnd, edge: usize, wanted: &mut Rect) {
        let (all, inside) = rects(window);
        let border = [all.size()[0] - inside[0], all.size()[1] - inside[1]];
        let size = wanted.size();
        let [w, h] = inner.face.fit([(size[0] - border[0]).max(1), (size[1] - border[1]).max(1)]);
        let (w, h) = (w + border[0], h + border[1]);
        // From the left (1, 4, 7), or from the top (3, 4, 5).
        if matches!(edge, 1 | 4 | 7) { wanted.left = wanted.right - w } else { wanted.right = wanted.left + w }
        if matches!(edge, 3..=5) { wanted.top = wanted.bottom - h } else { wanted.bottom = wanted.top + h }
    }

    unsafe extern "system" fn messages(window: Hwnd, message: u32, w: usize, l: isize) -> isize {
        const SIZE: u32 = 0x0005;
        const CLOSE: u32 = 0x0010;
        const KEY_DOWN: u32 = 0x0100;
        const TIMER: u32 = 0x0113;
        const SIZING: u32 = 0x0214;
        const EXIT_SIZE_MOVE: u32 = 0x0232;
        const DPI_CHANGED: u32 = 0x02E0;
        if message == TIMER && window as isize == OWNER.get() {
            if let Some(beat) = BEAT.get() {
                beat();
            }
            return 0;
        }
        if let Some(inner) = inner_of(window) {
            match message {
                CLOSE => {
                    inner.closing.set(true);
                    return 0;
                }
                KEY_DOWN => {
                    if let Some(key) = key(w) {
                        inner.keys.borrow_mut().push(key);
                        return 0;
                    }
                }
                SIZE if !inner.ours.get() => {
                    let (_, inside) = rects(window);
                    if inner.face.can_resize() && inside[0] > 0 && inside[1] > 0 {
                        inner.face.resize(inside);
                    }
                }
                SIZING if l != 0 => {
                    // SAFETY: what Windows gives with this message.
                    pulled(&inner, window, w, unsafe { &mut *std::ptr::with_exposed_provenance_mut::<Rect>(l as usize) });
                    return 1;
                }
                // What it keeps may have its size in it.
                EXIT_SIZE_MOVE => touch(),
                DPI_CHANGED if inner.sight == PER_SCREEN => {
                    // On another screen: the plug-in draws at its scale.
                    if inner.face.scale(f64::from((w & 0xFFFF) as u32) / 96.0)
                        && let Some(size) = inner.face.size()
                    {
                        resize(window as isize, size);
                    }
                    return 0;
                }
                _ => {}
            }
        }
        // SAFETY: the message as it came.
        unsafe { DefWindowProcW(window, message, w, l) }
    }
}

#[cfg(not(windows))]
mod system {
    use super::*;

    pub fn prepare(_: Beat) {}

    pub fn touched() -> bool {
        false
    }

    pub fn resize(_: isize, _: [i32; 2]) -> bool {
        false
    }

    #[derive(Clone, Copy)]
    pub struct Eyes;

    impl Eyes {
        pub fn open(self) {}
    }

    /// Not there yet: no frame is ever made.
    pub struct Frame(std::convert::Infallible);

    impl Frame {
        pub fn open(_: Rc<dyn Face>, _: &Wanted) -> Result<Frame, String> {
            Err("not on this system yet".into())
        }

        pub fn sight(&self) {}

        pub fn eyes(&self) -> Eyes {
            Eyes
        }

        pub fn is_closing(&self) -> bool {
            match self.0 {}
        }

        pub fn keys(&self) -> Vec<Key> {
            match self.0 {}
        }

        pub fn at(&self) -> Option<[i32; 2]> {
            match self.0 {}
        }

        pub fn raise(&self) {}
    }
}

#[cfg(windows)]
pub(crate) use system::touch;
