//! What it takes for a panel to live in a window of its own, on another screen if need be
//! (`dock` says which panels do).
//!
//! `egui` gives each window its own mouse, keyboard and count of frames. The editor, though, was
//! written for one window, and people do not care which one has the focus. So:
//! - a key typed in such a window goes through the shortcuts of the editor first, as in the main one
//!   ([`Relay`]): Space plays, Ctrl+Z undoes;
//! - what is dragged from a panel is dropped on the timeline of the main window, whichever window it
//!   leaves from;
//! - the mouse held in any window is a gesture in progress ([`any_down`]), and there is one count of
//!   frames for all ([`frame`]).
//!
//! Where a window is, is asked of the system and given back to it in pixels of the whole desktop
//! ([`Spot`]): the screens may not have the same scale.

use std::sync::Arc;

use eframe::egui::{self, Context, Event, Key, Modifiers, PointerButton, Pos2, Rect, ViewportId};
use rveg_core::tr;

use crate::app::Payload;
use crate::keys::{self, Cmd};

/// The frames of the interface, the same count in all its windows.
pub fn frame(ctx: &Context) -> u64 {
    ctx.cumulative_frame_nr_for(ViewportId::ROOT)
}

/// The windows of the editor.
fn known(ctx: &Context) -> Vec<ViewportId> {
    ctx.input(|i| i.raw.viewports.keys().copied().collect())
}

/// A button of the mouse is held, in any window.
pub fn any_down(ctx: &Context) -> bool {
    ctx.input(|i| i.pointer.any_down()) || known(ctx).into_iter().any(|id| ctx.input_for(id, |i| i.pointer.any_down()))
}

/// The mouse was pressed in another window than this one.
pub fn pressed_in_another(ctx: &Context) -> bool {
    let here = ctx.viewport_id();
    known(ctx).into_iter().any(|id| id != here && ctx.input_for(id, |i| i.pointer.any_pressed()))
}

/// The inside of a window on the desktop, in pixels, and its pixels per point. `None`: the system does
/// not say (Wayland).
pub fn inside(ctx: &Context, id: ViewportId) -> Option<(Rect, f32)> {
    ctx.input_for(id, |i| {
        let scale = i.pixels_per_point();
        let rect = i.raw.viewports.get(&id)?.inner_rect?;
        Some((Rect::from_min_max((rect.min.to_vec2() * scale).to_pos2(), (rect.max.to_vec2() * scale).to_pos2()), scale))
    })
}

/// A point of a window → pixels of the desktop.
pub fn on_desktop(ctx: &Context, id: ViewportId, p: Pos2) -> Option<Pos2> {
    inside(ctx, id).map(|(r, scale)| r.min + p.to_vec2() * scale)
}

/// Pixels of the desktop → a point of a window.
pub fn in_window(ctx: &Context, id: ViewportId, p: Pos2) -> Option<Pos2> {
    inside(ctx, id).map(|(r, scale)| ((p - r.min) / scale).to_pos2())
}

/// Where a window is, in pixels of the desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spot {
    /// Its top left corner; `None`: over the middle of the editor.
    pub at: Option<[i32; 2]>,
    /// With its borders; `None`: the size that suits its panel.
    pub size: Option<[i32; 2]>,
    /// It fills the screen where `at` is; the rest is for when it no longer does.
    pub full: bool,
}

impl Spot {
    /// As words of the layout file.
    pub fn write(&self) -> String {
        let pair = |p: Option<[i32; 2]>| p.map_or("- -".to_owned(), |[a, b]| format!("{a} {b}"));
        format!("{} {} {}", pair(self.at), pair(self.size), u8::from(self.full))
    }

    pub fn read(words: &[&str]) -> Option<Spot> {
        let [x, y, w, h, full] = words else { return None };
        let pair = |a: &str, b: &str| Some([a.parse::<i32>().ok()?, b.parse::<i32>().ok()?]).filter(|p| p.iter().all(|v| v.abs() < 100_000));
        Some(Spot { at: pair(x, y), size: pair(w, h).filter(|s| s.iter().all(|v| *v >= 100)), full: *full == "1" })
    }

    /// The same, with its title within reach on one of these screens: one of them may be gone since.
    fn within(self, screens: &[Screen]) -> Spot {
        let Some([x, y]) = self.at else { return self };
        let w = self.size.map_or(300, |s| s[0]);
        // Enough of its title to take it by.
        let seen = |s: &Screen| {
            let [l, t, r, b] = s.room;
            (x + w).min(r) - x.max(l) >= 80 && y >= t - 20 && y <= b - 40
        };
        if screens.is_empty() || screens.iter().any(seen) { self } else { Spot { at: None, ..self } }
    }
}

/// A screen of the computer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    /// Left, top, right, bottom, in pixels of the desktop.
    pub all: [i32; 4],
    /// Without the taskbar.
    pub room: [i32; 4],
}

/// On which side of the screen of the editor another one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beside {
    Left,
    Right,
    Above,
    Below,
}

impl Beside {
    /// To fill that screen, in a menu; `nth`: how many there are before it on that side.
    pub fn full_size(self, nth: usize) -> String {
        let text = match self {
            Beside::Left => tr!("Full size on the left screen"),
            Beside::Right => tr!("Full size on the right screen"),
            Beside::Above => tr!("Full size on the screen above"),
            Beside::Below => tr!("Full size on the screen below"),
        };
        if nth > 0 { format!("{text} ({})", nth + 1) } else { text.to_owned() }
    }
}

/// The screen `p` is on (pixels of the desktop), else the closest.
fn closest(screens: &[Screen], p: [i32; 2]) -> Option<Screen> {
    let away = |s: &Screen| {
        let [l, t, r, b] = s.all;
        let (dx, dy) = ((l - p[0]).max(p[0] - r + 1).max(0), (t - p[1]).max(p[1] - b + 1).max(0));
        i64::from(dx).pow(2) + i64::from(dy).pow(2)
    };
    screens.iter().min_by_key(|s| away(s)).copied()
}

/// The other screens than the one `p` is on, and where they are from there.
fn others(screens: &[Screen], p: [i32; 2]) -> Vec<(Beside, Screen)> {
    let Some(here) = closest(screens, p) else { return Vec::new() };
    let mut out: Vec<(Beside, Screen)> = screens
        .iter()
        .filter(|s| **s != here)
        .map(|s| {
            // Past one of its edges, else on the side its middle is the most.
            let middle = |r: [i32; 4], k: usize| (r[k] + r[k + 2]) / 2;
            let (dx, dy) = (middle(s.all, 0) - middle(here.all, 0), middle(s.all, 1) - middle(here.all, 1));
            let sideways = s.all[2] <= here.all[0] || s.all[0] >= here.all[2] || dx.abs() > dy.abs();
            let beside = match (sideways, if sideways { dx < 0 } else { dy < 0 }) {
                (true, true) => Beside::Left,
                (true, false) => Beside::Right,
                (false, true) => Beside::Above,
                (false, false) => Beside::Below,
            };
            (beside, *s)
        })
        .collect();
    out.sort_by_key(|(_, s)| (s.all[0], s.all[1]));
    out
}

/// The middle of the main window, in pixels of the desktop.
fn middle(ctx: &Context) -> [i32; 2] {
    let c = inside(ctx, ViewportId::ROOT).map_or(Pos2::ZERO, |(r, _)| r.center());
    [c.x as i32, c.y as i32]
}

/// The other screens than the one of the main window.
pub fn other_screens(ctx: &Context) -> Vec<(Beside, Screen)> {
    others(&os::screens(), middle(ctx))
}

/// The screen of the main window; `None`: the system does not say.
pub fn screen_of(ctx: &Context) -> Option<Screen> {
    closest(&os::screens(), middle(ctx))
}

/// The rank of a screen among all of them, in the order of the system; `None`: it is no longer there.
pub fn rank(screen: &Screen) -> Option<usize> {
    os::screens().iter().position(|s| s.all == screen.all)
}

/// The screen stays lit, and the computer awake, while something plays: nobody touches them then.
pub fn stay_awake(on: bool) {
    os::stay_awake(on);
}

/// The editor closes: its windows go at once, whatever it still has to end.
pub fn leave() {
    os::visible().into_iter().for_each(os::hide);
}

/// A window of the system, once it is found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handle(isize);

impl Handle {
    /// The main window.
    pub fn of(frame: &eframe::Frame) -> Handle {
        use eframe::wgpu::rwh::{HasWindowHandle, RawWindowHandle};
        match frame.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => Handle(h.hwnd.get()),
            _ => Handle(0),
        }
    }

    /// Its number for the system; 0: there is none.
    pub fn raw(self) -> isize {
        self.0
    }

    /// The one just made with this title, that is none of `known`.
    pub fn titled(title: &str, known: &[Handle]) -> Option<Handle> {
        os::titled(title).into_iter().map(Handle).find(|h| !known.contains(h))
    }

    /// Stays above `main`, and goes down with it.
    pub fn belongs_to(self, main: Handle) {
        if self.0 != 0 && main.0 != 0 {
            os::own(self.0, main.0);
        }
    }

    /// Puts it somewhere; over the middle of `main` without a place, or if its screen is gone. `nth`:
    /// how many are there already. `shown`: it is; otherwise it is up to who shows it to fill the
    /// screen.
    pub fn put(self, spot: Spot, main: Handle, nth: usize, shown: bool) {
        let spot = spot.within(&os::screens());
        if shown && self.spot().is_none_or(|s| s.full) {
            os::show(self.0, false);
        }
        let Some([l, t, r, b]) = os::rect(self.0) else { return };
        let [w, h] = spot.size.unwrap_or([r - l, b - t]);
        let [x, y] = spot.at.unwrap_or_else(|| {
            let [l, t, r, b] = os::rect(main.0).unwrap_or([0, 0, 1600, 900]);
            let step = 28 * (nth % 8) as i32;
            [(l + r - w) / 2 + step, ((t + b - h) / 2).max(t + 40) + step]
        });
        os::put(self.0, [x, y, w, h]);
        // On a screen of another scale, it was given another size on its way.
        if os::rect(self.0).is_some_and(|now| now != [x, y, x + w, y + h]) && spot.size.is_some() {
            os::put(self.0, [x, y, w, h]);
        }
        if shown && spot.full {
            os::show(self.0, true);
        }
    }

    /// Above the other windows, with the keyboard. (Asked of `winit`, that would press Alt.)
    pub fn raise(self) {
        os::raise(self.0);
    }

    /// Moves it, as it is.
    pub fn slide(self, x: i32, y: i32) {
        os::slide(self.0, x, y);
    }

    /// Where it is now; `None`: put away in the taskbar.
    pub fn spot(self) -> Option<Spot> {
        os::spot(self.0).map(|([l, t, r, b], full)| Spot { at: Some([l, t]), size: Some([r - l, b - t]), full })
    }
}

/// Where a window is, as `egui` knows it: for the systems that place it themselves. `before`: where it
/// was, its place when it no longer fills the screen.
pub fn told(ctx: &Context, id: ViewportId, before: Spot) -> Option<Spot> {
    ctx.input_for(id, |i| {
        let scale = i.pixels_per_point();
        let info = i.raw.viewports.get(&id).filter(|v| v.minimized != Some(true))?;
        if info.maximized == Some(true) {
            return Some(Spot { full: true, ..before });
        }
        let pixels = |x: f32, y: f32| [(x * scale).round() as i32, (y * scale).round() as i32];
        Some(Spot { at: info.outer_rect.map(|r| pixels(r.min.x, r.min.y)), size: info.inner_rect.map(|r| pixels(r.width(), r.height())), full: false })
    })
}

/// Something dragged from a panel in a window of its own.
struct Brought {
    from: ViewportId,
    payload: Arc<Payload>,
    /// Pixels of the desktop.
    at: Pos2,
    dropped: bool,
}

/// What goes from the other windows to the main one, at its next frame.
#[derive(Default)]
pub struct Relay {
    keys: Vec<Event>,
    /// The window they were typed in: what the shortcuts leave goes back there.
    typed_in: Option<ViewportId>,
    /// Those held there, to let go of if it loses the keyboard.
    held: Vec<Key>,
    brought: Option<Brought>,
    /// The mouse was brought over the main window.
    over: bool,
    /// One of the other windows has the keyboard.
    focused: bool,
}

/// A key, or one of the three that the system turns into something else.
fn is_key(e: &Event) -> bool {
    matches!(e, Event::Key { .. } | Event::Copy | Event::Cut | Event::Paste(_))
}

impl Relay {
    /// Where something is being dragged from one of the windows, on the desktop.
    pub fn brought_at(&self) -> Option<Pos2> {
        self.brought.as_ref().map(|b| b.at)
    }

    /// What the main window is about to receive: adds what was typed and dragged elsewhere.
    /// `covered`: another window of the editor is over it, at that place.
    pub fn deliver(&mut self, ctx: &Context, raw: &mut egui::RawInput, covered: bool) {
        raw.events.append(&mut self.keys);
        let here = self.brought.as_ref().filter(|_| !covered).and_then(|b| {
            let rect = raw.viewports.get(&ViewportId::ROOT)?.inner_rect?;
            let scale = ctx.input_for(ViewportId::ROOT, |i| i.pixels_per_point());
            let p = (b.at.to_vec2() / scale - rect.min.to_vec2()).to_pos2();
            Rect::from_min_size(Pos2::ZERO, rect.size()).contains(p).then_some(p)
        });
        match here {
            Some(pos) => {
                raw.events.push(Event::PointerMoved(pos));
                if let Some(b) = self.brought.as_ref().filter(|b| b.dropped) {
                    egui::DragAndDrop::set_payload(ctx, Payload::clone(&b.payload));
                    raw.events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
                }
            }
            None if self.over => raw.events.push(Event::PointerGone),
            None => {}
        }
        self.over = here.is_some();
        if self.brought.as_ref().is_some_and(|b| b.dropped) {
            self.brought = None;
        }
    }

    /// What was typed in a window that is drawn on its own, with a relay of its own. What the shortcuts
    /// leave is for nobody.
    pub fn join(&mut self, other: &mut Relay) {
        self.keys.append(&mut other.keys);
        self.focused |= std::mem::take(&mut other.focused);
        other.typed_in = None;
    }

    pub fn has_keys(&self) -> bool {
        !self.keys.is_empty()
    }

    /// In the main window, before anything is drawn: with the keyboard elsewhere, no field of it is
    /// being typed in.
    pub fn begin(&mut self, ctx: &Context) {
        if std::mem::take(&mut self.focused) && ctx.egui_wants_keyboard_input() {
            ctx.memory_mut(|m| m.stop_text_input());
        }
    }

    /// In the main window: the keys its shortcuts left, and the window they are for.
    pub fn left(&mut self, ctx: &Context) -> Option<(ViewportId, Vec<Event>)> {
        let to = self.typed_in.take()?;
        Some((to, ctx.input(|i| i.events.iter().filter(|e| is_key(e)).cloned().collect())))
    }

    /// In a window of its own, before its panels: takes the keys that may be shortcuts, and gives back
    /// those that were not (`left`). `asked` receives the commands that work even while typing.
    /// Returns whether something is being typed there.
    pub fn listen(&mut self, ctx: &Context, left: Vec<Event>, asked: &mut Vec<Cmd>) -> bool {
        let here = ctx.viewport_id();
        let focused = ctx.input(|i| i.focused);
        self.focused |= focused;
        if !focused && ctx.egui_wants_keyboard_input() {
            ctx.memory_mut(|m| m.stop_text_input());
        }
        let typing = ctx.egui_wants_keyboard_input();
        let (mut lost, mut modifiers) = (false, None);
        ctx.input(|i| {
            for e in &i.events {
                match e {
                    Event::WindowFocused(false) => lost = true,
                    Event::ModifiersChanged(m) => modifiers = Some(*m),
                    _ => {}
                }
            }
        });
        self.keys.extend(modifiers.map(Event::ModifiersChanged));
        if typing {
            for &(chord, cmd) in keys::bindings().iter().filter(|b| b.1.global()) {
                asked.extend(std::iter::repeat_n(cmd, keys::pressed(ctx, chord, !cmd.keep_event(), cmd.repeats())));
            }
        } else {
            let taken: Vec<Event> = ctx.input_mut(|i| {
                let (keys, rest) = std::mem::take(&mut i.events).into_iter().partition(is_key);
                i.events = rest;
                keys
            });
            for e in &taken {
                if let Event::Key { key, pressed, .. } = e {
                    self.held.retain(|k| k != key);
                    if *pressed {
                        self.held.push(*key);
                    }
                }
            }
            if !taken.is_empty() {
                self.typed_in = Some(here);
                self.keys.extend(taken);
                ctx.request_repaint();
            }
            ctx.input_mut(|i| i.events.extend(left));
        }
        if lost {
            // Let go of elsewhere: nobody will say so.
            self.keys.extend(self.held.drain(..).map(|key| Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE }));
        }
        typing
    }

    /// In a window of its own, after its panels: what is dragged from them.
    pub fn carry(&mut self, ctx: &Context) {
        let here = ctx.viewport_id();
        let (at, down, dropped) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down(), i.pointer.primary_released()));
        if !(down || dropped) {
            // Let go of without a word (the window lost the mouse).
            self.brought.take_if(|b| b.from == here && !b.dropped);
            return;
        }
        let Some(payload) = egui::DragAndDrop::payload::<Payload>(ctx) else {
            // Given up (Escape), or nothing.
            if self.brought.take().is_some() {
                ctx.request_repaint();
            }
            return;
        };
        if let Some(at) = at.and_then(|p| on_desktop(ctx, here, p)) {
            self.brought = Some(Brought { from: here, payload, at, dropped });
            ctx.request_repaint();
        }
    }
}

/// Automated checks: what the script does in the other windows. As in the main one, the real mouse and
/// keyboard do nothing there meanwhile.
#[derive(Default)]
pub struct Acted(Vec<(ViewportId, Event)>);

impl Acted {
    pub fn add(ctx: &Context, window: ViewportId, events: Vec<Event>) {
        ctx.with_plugin(|a: &mut Acted| a.0.extend(events.into_iter().map(|e| (window, e))));
        ctx.request_repaint_of(window);
    }
}

impl egui::Plugin for Acted {
    fn debug_name(&self) -> &'static str {
        "acted"
    }

    fn input_hook(&mut self, _ctx: &Context, input: &mut egui::RawInput) {
        if input.viewport_id != ViewportId::ROOT {
            input.events.retain(|e| !by_hand(e));
            let (here, others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.0).into_iter().partition(|a| a.0 == input.viewport_id);
            input.events.extend(here.into_iter().map(|a| a.1));
            self.0 = others;
        }
    }
}

/// Someone at the computer did this.
pub fn by_hand(e: &Event) -> bool {
    matches!(
        e,
        Event::PointerMoved(_)
            | Event::MouseMoved(_)
            | Event::PointerButton { .. }
            | Event::PointerGone
            | Event::MouseWheel { .. }
            | Event::Key { .. }
            | Event::Text(_)
            | Event::ModifiersChanged(_)
            | Event::Copy
            | Event::Cut
            | Event::Paste(_)
            | Event::Zoom(_)
            | Event::Touch { .. }
    )
}

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use super::Screen;

    type Hwnd = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    impl Rect {
        fn sides(self) -> [i32; 4] {
            [self.left, self.top, self.right, self.bottom]
        }
    }

    #[repr(C)]
    #[derive(Default)]
    struct Placement {
        length: u32,
        flags: u32,
        show: u32,
        min: [i32; 2],
        max: [i32; 2],
        normal: Rect,
    }

    #[repr(C)]
    #[derive(Default)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }

    type WindowProc = unsafe extern "system" fn(Hwnd, isize) -> i32;
    type MonitorProc = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut Rect, isize) -> i32;

    type WindowProcedure = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

    const OWNER: i32 = -8;
    const NO_SIZE: u32 = 0x0001;
    const NO_ZORDER: u32 = 0x0004;
    const NO_ACTIVATE: u32 = 0x0010;
    const MAXIMIZED: u32 = 3;
    const RESTORED: i32 = 9;
    const UNTIL_TOLD: u32 = 0x8000_0000;
    const COMPUTER: u32 = 1;
    const SCREEN: u32 = 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumThreadWindows(thread: u32, callback: WindowProc, param: isize) -> i32;
        fn GetWindowTextW(window: Hwnd, text: *mut u16, max: i32) -> i32;
        fn SetWindowLongPtrW(window: Hwnd, index: i32, value: isize) -> isize;
        fn GetWindowRect(window: Hwnd, rect: *mut Rect) -> i32;
        fn GetWindowPlacement(window: Hwnd, placement: *mut Placement) -> i32;
        fn IsIconic(window: Hwnd) -> i32;
        fn IsZoomed(window: Hwnd) -> i32;
        fn IsWindowVisible(window: Hwnd) -> i32;
        fn CallWindowProcW(proc: isize, window: Hwnd, message: u32, w: usize, l: isize) -> isize;
        fn SetWindowPos(window: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
        fn SetForegroundWindow(window: Hwnd) -> i32;
        fn ShowWindow(window: Hwnd, how: i32) -> i32;
        fn EnumDisplayMonitors(dc: *mut c_void, clip: *const Rect, callback: MonitorProc, param: isize) -> i32;
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MonitorInfo) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        safe fn GetCurrentThreadId() -> u32;
        safe fn SetThreadExecutionState(what: u32) -> u32;
    }

    /// The windows of the interface.
    fn all() -> Vec<isize> {
        unsafe extern "system" fn each(window: Hwnd, found: isize) -> i32 {
            // SAFETY: `found` is the list given to EnumThreadWindows below.
            unsafe { &mut *(found as *mut Vec<isize>) }.push(window as isize);
            1
        }
        let mut found: Vec<isize> = Vec::new();
        // SAFETY: `found` outlives the enumeration, which calls `each` before returning.
        unsafe { EnumThreadWindows(GetCurrentThreadId(), each, &mut found as *mut _ as isize) };
        found
    }

    /// Those that are seen.
    pub fn visible() -> Vec<isize> {
        // SAFETY: a window handle given by Windows.
        all().into_iter().filter(|w| unsafe { IsWindowVisible(*w as Hwnd) } != 0).collect()
    }

    pub fn stay_awake(on: bool) {
        SetThreadExecutionState(if on { UNTIL_TOLD | COMPUTER | SCREEN } else { UNTIL_TOLD });
    }

    pub fn hide(window: isize) {
        const HIDDEN: i32 = 0;
        // SAFETY: a window that is gone is an error, not a fault.
        unsafe { ShowWindow(window as Hwnd, HIDDEN) };
    }

    /// Those with this title.
    pub fn titled(title: &str) -> Vec<isize> {
        let mut found = all();
        found.retain(|w| {
            let mut text = [0u16; 256];
            // SAFETY: a window handle given by Windows, and a buffer of the length given.
            let n = unsafe { GetWindowTextW(*w as Hwnd, text.as_mut_ptr(), text.len() as i32) };
            String::from_utf16_lossy(&text[..n.max(0) as usize]) == title
        });
        found
    }

    /// Its messages before this module saw them first: the same for all, they are made by `winit`.
    static NEXT: AtomicIsize = AtomicIsize::new(0);

    /// A window that filled the screen comes back so with its owner: left to itself, Windows gives it
    /// its small size.
    unsafe extern "system" fn first(window: Hwnd, message: u32, w: usize, l: isize) -> isize {
        const SHOW_WINDOW: u32 = 0x0018;
        const OWNER_OPENS: isize = 3;
        const AS_IT_WAS: i32 = 8;
        // SAFETY: the window this message is for; the rest goes on to who had it before.
        unsafe {
            if message == SHOW_WINDOW && l == OWNER_OPENS && IsZoomed(window) != 0 {
                ShowWindow(window, AS_IT_WAS);
                return 0;
            }
            CallWindowProcW(NEXT.load(Ordering::Relaxed), window, message, w, l)
        }
    }

    pub fn own(window: isize, owner: isize) {
        const PROCEDURE: i32 = -4;
        // SAFETY: two windows of this thread; for one without a parent, the first index is its owner.
        // The procedure is replaced once, the messages of this thread are not read meanwhile.
        unsafe {
            SetWindowLongPtrW(window as Hwnd, OWNER, owner);
            let first = first as WindowProcedure as usize as isize;
            let next = SetWindowLongPtrW(window as Hwnd, PROCEDURE, first);
            if next != 0 && next != first {
                NEXT.store(next, Ordering::Relaxed);
            }
        }
    }

    pub fn rect(window: isize) -> Option<[i32; 4]> {
        let mut r = Rect::default();
        // SAFETY: `r` is a valid RECT; a window that is gone is an error, not a fault.
        (unsafe { GetWindowRect(window as Hwnd, &mut r) } != 0).then(|| r.sides())
    }

    pub fn put(window: isize, [x, y, w, h]: [i32; 4]) {
        // SAFETY: as above.
        unsafe { SetWindowPos(window as Hwnd, std::ptr::null_mut(), x, y, w, h, NO_ZORDER | NO_ACTIVATE) };
    }

    pub fn slide(window: isize, x: i32, y: i32) {
        // SAFETY: as above.
        unsafe { SetWindowPos(window as Hwnd, std::ptr::null_mut(), x, y, 0, 0, NO_SIZE | NO_ZORDER | NO_ACTIVATE) };
    }

    pub fn raise(window: isize) {
        // SAFETY: as above.
        unsafe {
            if IsIconic(window as Hwnd) != 0 {
                ShowWindow(window as Hwnd, RESTORED);
            }
            SetForegroundWindow(window as Hwnd);
        }
    }

    /// Fills the screen it is on, or no longer does.
    pub fn show(window: isize, full: bool) {
        // SAFETY: as above.
        unsafe { ShowWindow(window as Hwnd, if full { MAXIMIZED as i32 } else { RESTORED }) };
    }

    /// Its rectangle when it does not fill the screen, and whether it does.
    pub fn spot(window: isize) -> Option<([i32; 4], bool)> {
        let mut p = Placement { length: size_of::<Placement>() as u32, ..Default::default() };
        // SAFETY: a WINDOWPLACEMENT whose length is given.
        if unsafe { IsIconic(window as Hwnd) != 0 || GetWindowPlacement(window as Hwnd, &mut p) == 0 } {
            return None;
        }
        // Against the side of a screen, its normal place is not where it is.
        if p.show == MAXIMIZED { Some((p.normal.sides(), true)) } else { rect(window).map(|r| (r, false)) }
    }

    pub fn screens() -> Vec<Screen> {
        unsafe extern "system" fn each(monitor: *mut c_void, _dc: *mut c_void, _rect: *mut Rect, found: isize) -> i32 {
            let mut info = MonitorInfo { size: size_of::<MonitorInfo>() as u32, ..Default::default() };
            // SAFETY: a monitor given by Windows, a MONITORINFO whose size is given.
            if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
                // SAFETY: `found` is the list given to EnumDisplayMonitors below.
                unsafe { &mut *(found as *mut Vec<Screen>) }.push(Screen { all: info.monitor.sides(), room: info.work.sides() });
            }
            1
        }
        let mut found: Vec<Screen> = Vec::new();
        // SAFETY: `found` outlives the enumeration, which calls `each` before returning.
        unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), each, &mut found as *mut _ as isize) };
        found
    }
}

/// Elsewhere, the system places the windows.
#[cfg(not(windows))]
mod os {
    use super::Screen;

    pub fn titled(_title: &str) -> Vec<isize> {
        Vec::new()
    }

    pub fn own(_window: isize, _owner: isize) {}

    pub fn rect(_window: isize) -> Option<[i32; 4]> {
        None
    }

    pub fn put(_window: isize, _rect: [i32; 4]) {}

    pub fn slide(_window: isize, _x: i32, _y: i32) {}

    pub fn visible() -> Vec<isize> {
        Vec::new()
    }

    pub fn stay_awake(_on: bool) {}

    pub fn hide(_window: isize) {}

    pub fn raise(_window: isize) {}

    pub fn show(_window: isize, _full: bool) {}

    pub fn spot(_window: isize) -> Option<([i32; 4], bool)> {
        None
    }

    pub fn screens() -> Vec<Screen> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(l: i32, t: i32, r: i32, b: i32) -> Screen {
        Screen { all: [l, t, r, b], room: [l, t, r, b - 48] }
    }

    #[test]
    fn a_window_comes_back_where_it_was_or_over_the_editor_if_its_screen_is_gone() {
        let spot = Spot { at: Some([-1800, 200]), size: Some([900, 700]), full: true };
        let back = |s: &str| Spot::read(&s.split(' ').collect::<Vec<_>>());
        assert_eq!(back(&spot.write()), Some(spot));
        assert_eq!(back(&Spot::default().write()), Some(Spot::default()));
        assert_eq!(back("1 2 3 4 0"), Some(Spot { at: Some([1, 2]), size: None, full: false }), "too small to be seen");
        assert_eq!(back("999999999 2 300 400 0").and_then(|s| s.at), None);
        assert_eq!(back("1 2 3"), None);
        let (main, left) = (screen(0, 0, 2560, 1440), screen(-1920, 156, 0, 1236));
        assert_eq!(spot.within(&[main, left]), spot);
        assert_eq!(spot.within(&[main]).at, None, "unplugged");
        assert_eq!(spot.within(&[]), spot, "a system that does not say");
        // Its title under the bottom of the screen, or all but gone past its side.
        assert_eq!(Spot { at: Some([100, 1430]), ..spot }.within(&[main]).at, None);
        assert_eq!(Spot { at: Some([-860, 100]), ..spot }.within(&[main]).at, None);
        assert_eq!(Spot { at: Some([-700, 100]), ..spot }.within(&[main]).at, Some([-700, 100]));
    }

    #[test]
    fn the_other_screens_are_named_from_the_one_of_the_editor() {
        let (main, left, right) = (screen(0, 0, 2560, 1440), screen(-1920, 156, 0, 1236), screen(2560, 582, 4480, 1662));
        let above = screen(300, -1080, 2220, 0);
        let all = [main, right, left, above];
        assert_eq!(others(&all, [1000, 700]), [(Beside::Left, left), (Beside::Above, above), (Beside::Right, right)]);
        assert_eq!(others(&all, [-500, 500]).iter().map(|o| o.0).collect::<Vec<_>>(), [Beside::Right, Beside::Right, Beside::Right]);
        assert_eq!(others(&[main], [10, 10]), []);
        // Between two screens, or past them all: the nearest one.
        assert_eq!(others(&[main, left], [-1, 20]), [(Beside::Left, left)]);
    }
}
