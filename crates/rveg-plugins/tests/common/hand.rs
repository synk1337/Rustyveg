//! A mouse for the windows of the made up plug-ins: the messages that Windows would send them.

use std::ffi::c_void;

type Hwnd = *mut c_void;

#[link(name = "user32")]
unsafe extern "system" {
    fn FindWindowW(class: *const u16, title: *const u16) -> Hwnd;
    fn FindWindowExW(parent: Hwnd, after: Hwnd, class: *const u16, title: *const u16) -> Hwnd;
    fn PostMessageW(window: Hwnd, message: u32, w: usize, l: isize) -> i32;
    fn GetClientRect(window: Hwnd, rect: *mut [i32; 4]) -> i32;
    fn IsWindow(window: Hwnd) -> i32;
}

pub const MOVE: u32 = 0x0200;
pub const DOWN: u32 = 0x0201;
pub const UP: u32 = 0x0202;
pub const RIGHT_UP: u32 = 0x0205;
pub const MIDDLE_UP: u32 = 0x0208;
/// What the made up windows do besides.
pub const MENU: u32 = 0x8000;
pub const MENU_ENDS: u32 = 0x8001;
pub const FALLS: u32 = 0x8002;
pub const WIDER: u32 = 0x8003;

/// What it is on: a window, and what the plug-in draws inside.
pub struct Hand {
    frame: Hwnd,
    inside: Hwnd,
}

impl Hand {
    /// The window of this title, once the plug-in is in it and its size is right.
    pub fn on(title: &str) -> Option<Hand> {
        let wide = |t: &str| t.encode_utf16().chain([0]).collect::<Vec<u16>>();
        // SAFETY: texts that end by a zero.
        unsafe {
            let frame = FindWindowW(wide("Rustyveg plug-in").as_ptr(), wide(title).as_ptr());
            let inside = if frame.is_null() { frame } else { FindWindowExW(frame, std::ptr::null_mut(), wide("Rustyveg toy").as_ptr(), std::ptr::null()) };
            let hand = Hand { frame, inside };
            (!inside.is_null() && hand.frame() == hand.size()).then_some(hand)
        }
    }

    pub fn does(&self, what: u32, buttons: usize, [x, y]: [i32; 2]) {
        // SAFETY: numbers only.
        unsafe { PostMessageW(self.inside, what, buttons, (y as isize) << 16 | x as isize) };
    }

    /// A key on the frame.
    pub fn key(&self, code: u8) {
        const KEY_DOWN: u32 = 0x0100;
        // SAFETY: the same.
        unsafe { PostMessageW(self.frame, KEY_DOWN, code.into(), 0) };
    }

    pub fn size(&self) -> [i32; 2] {
        inside_of(self.inside)
    }

    pub fn frame(&self) -> [i32; 2] {
        inside_of(self.frame)
    }

    pub fn is_there(&self) -> bool {
        // SAFETY: a number.
        unsafe { IsWindow(self.frame) != 0 }
    }
}

fn inside_of(window: Hwnd) -> [i32; 2] {
    let mut r = [0; 4];
    // SAFETY: room for what is written; it stays empty for a window that is gone.
    unsafe { GetClientRect(window, &mut r) };
    [r[2], r[3]]
}

#[repr(C)]
struct Picture {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bits: u16,
    rest: [u32; 6],
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(like: *mut c_void) -> *mut c_void;
    fn CreateDIBSection(dc: *mut c_void, picture: *const Picture, usage: u32, bits: *mut *mut u8, section: *mut c_void, offset: u32) -> *mut c_void;
    fn SelectObject(dc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    fn DeleteDC(dc: *mut c_void) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(window: Hwnd, dc: *mut c_void, how: u32) -> i32;
    fn GetWindow(window: Hwnd, which: u32) -> Hwnd;
    fn SetWindowPos(window: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
}

/// The frame of this title, whatever is in it.
pub fn frame_of(title: &str) -> Option<Hand> {
    let wide = |t: &str| t.encode_utf16().chain([0]).collect::<Vec<u16>>();
    const CHILD: u32 = 5;
    // SAFETY: texts that end by a zero.
    unsafe {
        let frame = FindWindowW(wide("Rustyveg plug-in").as_ptr(), wide(title).as_ptr());
        (!frame.is_null()).then(|| Hand { frame, inside: GetWindow(frame, CHILD) })
    }
}

impl Hand {
    /// What is seen in the window, in a file (BMP).
    pub fn picture(&self, file: &std::path::Path) {
        // A graphics card does not draw what is on no screen: for a moment, it is on one, behind all the rest.
        const NO_SIZE_NOR_ACTIVATE: u32 = 0x11;
        let place = |at: i32| {
            // SAFETY: numbers only; the last of all windows.
            unsafe { SetWindowPos(self.frame, std::ptr::without_provenance_mut(1), at, at, 0, 0, NO_SIZE_NOR_ACTIVATE) };
        };
        place(100);
        std::thread::sleep(std::time::Duration::from_millis(400));
        let [w, h] = self.frame();
        let picture = Picture { size: 40, width: w, height: -h, planes: 1, bits: 32, rest: [0; 6] };
        const INSIDE_AS_SEEN: u32 = 3;
        // SAFETY: a picture of this size, which Windows makes and fills.
        let bytes = unsafe {
            let (dc, mut bits) = (CreateCompatibleDC(std::ptr::null_mut()), std::ptr::null_mut());
            let made = CreateDIBSection(dc, &picture, 0, &mut bits, std::ptr::null_mut(), 0);
            let before = SelectObject(dc, made);
            PrintWindow(self.frame, dc, INSIDE_AS_SEEN);
            let bytes = std::slice::from_raw_parts(bits, (w * h * 4) as usize).to_vec();
            SelectObject(dc, before);
            DeleteObject(made);
            DeleteDC(dc);
            bytes
        };
        place(-30_000);
        let mut all = b"BM".to_vec();
        for n in [54 + bytes.len() as u32, 0, 54, 40, w as u32, -h as u32, 1 | 32 << 16, 0, bytes.len() as u32, 0, 0, 0, 0] {
            all.extend(n.to_le_bytes());
        }
        all.extend(bytes);
        std::fs::write(file, all).unwrap();
    }
}
