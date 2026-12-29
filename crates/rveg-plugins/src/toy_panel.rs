//! The window of the plug-ins made here ([`crate::toy`]): a bar that is pulled, and buttons of the mouse that
//! do what others do from a menu. The tests send it the messages that a mouse would.

use std::rc::Rc;

/// What the window does to its plug-in. Everything here is asked on the first thread.
pub trait Body {
    /// Someone takes the gain, moves it (from 0 to 1), lets go of it.
    fn begin(&self);
    fn moved(&self, to: f64);
    fn end(&self);
    /// Something else than a setting changes.
    fn hidden(&self);
    /// All of them at once.
    fn preset(&self);
    /// It wants another size.
    fn grow(&self, size: [i32; 2]);
    fn level(&self) -> f64;
    fn fall(&self);
}

/// At 100 %.
pub const SIZE: [i32; 2] = [320, 120];

pub fn at_scale(scale: f64) -> [i32; 2] {
    SIZE.map(|v| (f64::from(v) * scale).round() as i32)
}

/// Its window, until it is dropped.
pub struct Panel {
    #[cfg_attr(not(windows), allow(dead_code))]
    window: isize,
    #[cfg_attr(not(windows), allow(dead_code))]
    body: Rc<Rc<dyn Body>>,
}

#[cfg(windows)]
mod system {
    use std::ffi::c_void;

    use super::*;

    type Hwnd = *mut c_void;

    #[repr(C)]
    struct Class {
        style: u32,
        procedure: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
        extra: [i32; 2],
        module: *mut c_void,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: *mut c_void,
        menu: *const u16,
        name: *const u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct Paint {
        dc: *mut c_void,
        erase: i32,
        rect: Rect,
        rest: [i32; 10],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(class: *const Class) -> u16;
        fn CreateWindowExW(ex: u32, class: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd, menu: *mut c_void, module: *mut c_void, data: *mut c_void) -> Hwnd;
        fn DestroyWindow(window: Hwnd) -> i32;
        fn DefWindowProcW(window: Hwnd, message: u32, w: usize, l: isize) -> isize;
        fn SetWindowLongPtrW(window: Hwnd, index: i32, value: isize) -> isize;
        fn GetWindowLongPtrW(window: Hwnd, index: i32) -> isize;
        fn GetClientRect(window: Hwnd, rect: *mut Rect) -> i32;
        fn SetWindowPos(window: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
        fn InvalidateRect(window: Hwnd, rect: *const Rect, erase: i32) -> i32;
        fn BeginPaint(window: Hwnd, paint: *mut Paint) -> *mut c_void;
        fn EndPaint(window: Hwnd, paint: *const Paint) -> i32;
        fn FillRect(dc: *mut c_void, rect: *const Rect, brush: *mut c_void) -> i32;
        fn PostMessageW(window: Hwnd, message: u32, w: usize, l: isize) -> i32;
        fn GetParent(window: Hwnd) -> Hwnd;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateSolidBrush(color: u32) -> *mut c_void;
        fn DeleteObject(object: *mut c_void) -> i32;
    }

    const USER_DATA: i32 = -21;

    impl Panel {
        pub fn open(parent: isize, [w, h]: [i32; 2], body: Rc<dyn Body>) -> Option<Panel> {
            let name: Vec<u16> = "Rustyveg toy".encode_utf16().chain([0]).collect();
            const CHILD: u32 = 0x4000_0000;
            const VISIBLE: u32 = 0x1000_0000;
            let null = std::ptr::null_mut;
            let body = Rc::new(body);
            // SAFETY: a class made the first time, refused then; what the window points to goes after it.
            unsafe {
                let class = Class { style: 0, procedure: messages, extra: [0; 2], module: null(), icon: null(), cursor: null(), background: null(), menu: std::ptr::null(), name: name.as_ptr() };
                RegisterClassW(&class);
                let window = CreateWindowExW(0, name.as_ptr(), std::ptr::null(), CHILD | VISIBLE, 0, 0, w, h, parent as Hwnd, null(), null(), null());
                if window.is_null() {
                    return None;
                }
                SetWindowLongPtrW(window, USER_DATA, Rc::as_ptr(&body) as isize);
                if std::env::var_os(crate::toy::TOY).is_some_and(|v| v == crate::toy::RESTLESS) {
                    let window = window as isize;
                    let _ = std::thread::Builder::new().name("someone".into()).spawn(move || someone(window));
                }
                Some(Panel { window: window as isize, body })
            }
        }

        pub fn resize(&self, [w, h]: [i32; 2]) {
            const NO_MOVE: u32 = 2;
            const NO_ZORDER: u32 = 4;
            const NO_ACTIVATE: u32 = 0x10;
            // SAFETY: our window.
            unsafe { SetWindowPos(self.window as Hwnd, std::ptr::null_mut(), 0, 0, w, h, NO_MOVE | NO_ZORDER | NO_ACTIVATE) };
        }

        pub fn draw(&self) {
            // SAFETY: our window.
            unsafe { InvalidateRect(self.window as Hwnd, std::ptr::null(), 0) };
        }
    }

    impl Drop for Panel {
        fn drop(&mut self) {
            // SAFETY: our window, gone already if its parent is.
            unsafe {
                SetWindowLongPtrW(self.window as Hwnd, USER_DATA, 0);
                DestroyWindow(self.window as Hwnd);
            }
            let _ = &self.body;
        }
    }

    /// Does what someone would, or would not, until the window is gone.
    fn someone(window: isize) {
        let mut dice = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |t| t.as_nanos() as u64) ^ window as u64;
        let mut draw = |most: u64| {
            dice = dice.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
            (dice >> 33) % most
        };
        let rest = |ms: u64| std::thread::sleep(std::time::Duration::from_millis(ms));
        // SAFETY: numbers only; it says no once the window is gone.
        let post = |on: isize, message: u32, w: usize, x: u64| unsafe { PostMessageW(on as Hwnd, message, w, x as isize) != 0 };
        loop {
            rest(20 + draw(500));
            // SAFETY: the same.
            let frame = unsafe { GetParent(window as Hwnd) } as isize;
            let there = match draw(100) {
                0..50 => {
                    let mut there = post(window, DOWN, 1, draw(320));
                    for _ in 0..draw(12) {
                        rest(draw(30));
                        there = post(window, MOVE, 1, draw(320));
                    }
                    // Sometimes the window is taken away under the hand.
                    if draw(20) > 0 { post(window, UP, 0, draw(320)) } else { there }
                }
                50..68 => post(window, RIGHT_UP, 0, 0),
                68..80 => post(window, MIDDLE_UP, 0, 0),
                80..88 => {
                    post(window, APP, 0, 0);
                    rest(draw(600));
                    post(window, APP + 1, 0, 0)
                }
                88..91 => post(window, APP + 3, 0, 0),
                91..95 => post(frame, KEY_DOWN, SPACE, 0),
                95..98 => post(frame, CLOSE, 0, 0),
                98 => post(window, APP + 2, 0, 0),
                _ => true,
            };
            if !there {
                return;
            }
        }
    }

    const PAINT: u32 = 0x000F;
    const CLOSE: u32 = 0x0010;
    const KEY_DOWN: u32 = 0x0100;
    const SPACE: usize = 0x20;
    const MOVE: u32 = 0x0200;
    const DOWN: u32 = 0x0201;
    const UP: u32 = 0x0202;
    const RIGHT_UP: u32 = 0x0205;
    const MIDDLE_UP: u32 = 0x0208;
    const APP: u32 = 0x8000;

    unsafe extern "system" fn messages(window: Hwnd, message: u32, w: usize, l: isize) -> isize {
        let mut inside = Rect::default();
        // SAFETY: what `open` gave, until the window goes.
        let body = unsafe {
            GetClientRect(window, &mut inside);
            let at = GetWindowLongPtrW(window, USER_DATA) as *const Rc<dyn Body>;
            if at.is_null() { return DefWindowProcW(window, message, w, l) } else { (*at).clone() }
        };
        let place = f64::from((l & 0xFFFF) as i16) / f64::from(inside.right.max(1));
        match message {
            DOWN => {
                body.begin();
                body.moved(place);
            }
            MOVE if w & 1 != 0 => body.moved(place),
            UP => body.end(),
            RIGHT_UP => body.hidden(),
            MIDDLE_UP => body.preset(),
            // A menu: it keeps the messages for itself until something is chosen.
            APP => crate::pump::menu(APP + 1),
            m if m == APP + 2 => body.fall(),
            m if m == APP + 3 => body.grow([inside.right + 40, inside.bottom + 20]),
            PAINT => unsafe {
                let mut paint: Paint = std::mem::zeroed();
                let dc = BeginPaint(window, &mut paint);
                let edge = (f64::from(inside.right) * body.level().clamp(0.0, 1.0)) as i32;
                for (rect, color) in [(Rect { right: edge, ..inside }, 0x0040_A0F0), (Rect { left: edge, ..inside }, 0x0050_3C32)] {
                    let brush = CreateSolidBrush(color);
                    FillRect(dc, &rect, brush);
                    DeleteObject(brush);
                }
                EndPaint(window, &paint);
            },
            _ => return unsafe { DefWindowProcW(window, message, w, l) },
        }
        if message != PAINT {
            unsafe { InvalidateRect(window, std::ptr::null(), 0) };
        }
        0
    }
}

#[cfg(not(windows))]
impl Panel {
    pub fn open(_: isize, _: [i32; 2], _: Rc<dyn Body>) -> Option<Panel> {
        None
    }

    pub fn resize(&self, _: [i32; 2]) {}

    pub fn draw(&self) {}
}
