//! The picture alone on a whole screen: over the editor, or on another screen while one edits on this
//! one. Both may be there at once.
//!
//! Each is a window without borders that covers its screen, and shows what the preview shows, with
//! nothing drawn on it: no handles, no zebras, no curtain. At rest, the picture gets the pixels that
//! the screen has ([`FullScreen::wide`]), whatever the quality of the preview.
//!
//! When the mouse moves, a bar comes up: playback, the place in the project, a photo, the other
//! screens, the way back. It goes away with the mouse cursor once the mouse rests.
//!
//! The keys typed there go through the shortcuts of the editor, as in any of its windows
//! ([`crate::windows::Relay`]); only Escape is taken here, and closes it. Over the editor, a command
//! that opens something in the window beneath leaves the full screen first ([`needs_the_editor`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use eframe::egui::{self, Align, Align2, Color32, CursorIcon, Key, Layout, Modifiers, Pos2, Rect, Sense, UiBuilder, Vec2, ViewportBuilder, ViewportClass, ViewportId, pos2, vec2};
use rveg_core::{FrameRate, Time, tr};

use crate::close_view::{CloseView, Stage};
use crate::direct::Shown;
use crate::keys::{self, Cmd, Section};
use crate::windows::{self, Beside, Handle, Relay, Screen};
use crate::{icons, theme};

/// The mouse at rest for this long (seconds): the bar goes away.
const REST: f64 = 2.2;

/// How long what is said over the picture stays (seconds).
const SAID: f64 = 4.0;

/// Height of the bar, its longest width, and what stays free under it.
const BAR: f32 = 44.0;
const LONGEST: f32 = 1100.0;
const UNDER: f32 = 22.0;

/// Where the picture may be alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Over the editor.
    Here,
    /// On another screen: on which side of this one, and which of those that are on that side.
    There(Beside, usize),
}

impl Place {
    /// In a menu.
    fn label(self) -> String {
        match self {
            Place::Here => tr!("Full size on this screen").to_owned(),
            Place::There(beside, nth) => beside.full_size(nth),
        }
    }

    /// In the preferences.
    pub fn write(self) -> String {
        let Place::There(beside, nth) = self else { return String::new() };
        format!("{},{nth}", ["left", "right", "above", "below"][beside as usize])
    }

    pub fn read(text: &str) -> Option<Place> {
        let (side, nth) = text.split_once(',')?;
        let beside = [Beside::Left, Beside::Right, Beside::Above, Beside::Below][["left", "right", "above", "below"].iter().position(|s| *s == side)?];
        Some(Place::There(beside, nth.parse().ok().filter(|n| *n < 16)?))
    }
}

/// The other screens, by their place.
fn others(ctx: &egui::Context) -> Vec<(Place, Screen)> {
    let mut out: Vec<(Place, Screen)> = Vec::new();
    for (beside, screen) in windows::other_screens(ctx) {
        let nth = out.iter().filter(|o| matches!(o.0, Place::There(b, _) if b == beside)).count();
        out.push((Place::There(beside, nth), screen));
    }
    out
}

/// Does this command show something in the main window? Under the picture, nobody would see it.
pub fn needs_the_editor(cmd: Cmd) -> bool {
    match cmd {
        Cmd::Save | Cmd::SaveVersion | Cmd::SavePhoto | Cmd::CopyPhoto | Cmd::FullScreen | Cmd::OtherScreen => false,
        Cmd::GoTo | Cmd::Find | Cmd::Record | Cmd::PasteSettings | Cmd::RemoveSettings | Cmd::Cameras => true,
        _ => matches!(cmd.section(), Section::File | Section::Windows),
    }
}

/// What the preview shows, and where it is in it.
#[derive(Clone)]
pub struct Seen {
    /// One picture, or both sides of a cut being trimmed; with a number that changes with its pixels.
    pub pictures: Vec<Option<(Shown, u64)>>,
    /// Their size, in pixels of the project (or of the media looked at).
    pub size: Vec2,
    pub at: Time,
    pub length: Time,
    pub rate: FrameRate,
    pub playing: bool,
}

impl Seen {
    pub fn nothing() -> Seen {
        Seen { pictures: Vec::new(), size: vec2(16.0, 9.0), at: Time::ZERO, length: Time::ZERO, rate: FrameRate::FPS_30, playing: false }
    }

    /// Would it be drawn the same way?
    fn same(&self, o: &Seen) -> bool {
        let pictures = |s: &Seen| s.pictures.iter().map(|p| p.as_ref().map(|(tex, stamp)| (tex.id(), *stamp))).collect::<Vec<_>>();
        (self.rate.frame_at(self.at), self.length, self.size, self.playing, self.rate) == (o.rate.frame_at(o.at), o.length, o.size, o.playing, o.rate) && pictures(self) == pictures(o)
    }
}

/// What was clicked in the bar, for the editor to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    Play,
    Go(Time),
    Photo,
    Copy,
}

/// The picture on one screen.
struct Window {
    id: u32,
    place: Place,
    /// The screen it covers, and its rank among all of them; `None` where the system does not say.
    screen: Option<(usize, Screen)>,
    /// How far it is: made out of sight, shown, then the keyboard is where it should be.
    step: u8,
    handle: Handle,
    view: Arc<Mutex<View>>,
}

impl Window {
    fn viewport(&self) -> ViewportId {
        ViewportId::from_hash_of(("the picture alone", self.id))
    }

    fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
pub struct FullScreen {
    windows: Vec<Window>,
    /// How many were made: each has a number of its own.
    made: u32,
    /// The other screen chosen last: the one the keyboard goes to.
    pub last: Option<Place>,
    /// The main window takes the keyboard back.
    back: bool,
}

impl FullScreen {
    /// `last`: the other screen used the last time.
    pub fn new(last: Option<Place>) -> FullScreen {
        FullScreen { last, ..Default::default() }
    }

    pub fn is_on(&self) -> bool {
        !self.windows.is_empty()
    }

    /// Over the editor?
    pub fn is_here(&self) -> bool {
        self.on().contains(&Place::Here)
    }

    fn on(&self) -> Vec<Place> {
        self.windows.iter().map(|w| w.place).collect()
    }

    pub fn viewports(&self) -> Vec<ViewportId> {
        self.windows.iter().map(Window::viewport).collect()
    }

    /// Width of the picture where it is the widest, in widths of the project.
    pub fn wide(&self) -> Option<f32> {
        self.windows.iter().map(|w| w.view().wide).reduce(f32::max)
    }

    fn close(&mut self, place: Place) {
        self.back |= place == Place::Here && self.is_here();
        self.windows.retain(|w| w.place != place);
    }

    pub fn leave(&mut self) {
        self.close(Place::Here);
    }

    /// There, or no longer there.
    pub fn toggle(&mut self, ctx: &egui::Context, place: Place) {
        ctx.request_repaint();
        if self.on().contains(&place) {
            return self.close(place);
        }
        if place != Place::Here {
            // One other screen at a time.
            self.windows.retain(|w| w.place == Place::Here);
            self.last = Some(place);
        }
        let screen = match place {
            Place::Here => windows::screen_of(ctx),
            _ => others(ctx).into_iter().find(|o| o.0 == place).map(|o| o.1),
        };
        self.open(ctx, place, screen);
    }

    fn open(&mut self, ctx: &egui::Context, place: Place, screen: Option<Screen>) {
        self.made += 1;
        let screen = screen.and_then(|s| Some((windows::rank(&s)?, s)));
        // Over the editor, the bar is there at first: it says how to come back.
        let moved = if place == Place::Here { ctx.input(|i| i.time) } else { f64::NEG_INFINITY };
        let view = View { place, blocked: false, seen: Seen::nothing(), on: Vec::new(), last: None, close: CloseView::default(), mouse: None, moved, wide: 0.0, said: None, leave: false, chosen: None, asks: Vec::new(), relay: Relay::default(), asked: Vec::new() };
        self.windows.push(Window { id: self.made, place, screen, step: 0, handle: Handle::default(), view: Arc::new(Mutex::new(view)) });
    }

    /// On the other screen chosen last, or the first one; over the editor if there is no other. `false`:
    /// there was none.
    pub fn toggle_other(&mut self, ctx: &egui::Context) -> bool {
        if let Some(place) = self.on().into_iter().find(|p| *p != Place::Here) {
            self.toggle(ctx, place);
            return true;
        }
        let place = quick(&others(ctx), self.last);
        self.toggle(ctx, place.unwrap_or(Place::Here));
        place.is_some()
    }

    /// Says something over the picture for a moment: there, nobody sees the bar at the bottom of the editor.
    pub fn say(&self, ctx: &egui::Context, text: &str) {
        for w in &self.windows {
            w.view().said = Some((text.to_owned(), ctx.input(|i| i.time)));
            ctx.request_repaint_of(w.viewport());
        }
    }

    /// The screens to choose from; returns the one clicked.
    pub fn menu(&self, ui: &mut egui::Ui) -> Option<Place> {
        menu(ui, &self.on(), self.last)
    }

    /// The keys typed in these windows, for the main one: before each of its frames.
    pub fn listen(&self, relay: &mut Relay, asked: &mut Vec<Cmd>) {
        for w in &self.windows {
            let v = &mut *w.view();
            relay.join(&mut v.relay);
            asked.append(&mut v.asked);
        }
    }

    /// What was done in them since the last frame.
    pub fn asks(&mut self, ctx: &egui::Context) -> Vec<Ask> {
        let (mut out, mut closed, mut chosen) = (Vec::new(), Vec::new(), None);
        for w in &self.windows {
            let v = &mut *w.view();
            out.append(&mut v.asks);
            chosen = chosen.or(v.chosen.take());
            if std::mem::take(&mut v.leave) {
                closed.push(w.place);
            }
        }
        for place in closed {
            self.close(place);
            self.back = true;
        }
        if let Some(place) = chosen {
            self.toggle(ctx, place);
        }
        out
    }

    /// The windows. `main`: that of the editor; `blocked`: it is asking something, nothing else answers.
    ///
    /// They are drawn on their own, when what they show changes: another screen may be slower, and the
    /// editor would follow its pace.
    pub fn show(&mut self, ctx: &egui::Context, main: Handle, blocked: bool, seen: &Seen) {
        self.follow_the_screens(ctx);
        let unseen = crate::robot::unseen();
        let (on, last) = (self.on(), self.last);
        let mut known: Vec<Handle> = self.windows.iter().map(|w| w.handle).collect();
        for w in &mut self.windows {
            let (viewport, title) = (w.viewport(), tr!("Picture in full screen"));
            {
                let v = &mut *w.view();
                if !v.seen.same(seen) || v.blocked != blocked || v.on != on || w.step < 4 {
                    (v.seen, v.blocked, v.last) = (seen.clone(), blocked, last);
                    v.on.clone_from(&on);
                    // Asked for at once, `egui` would draw it twice: for each frame that plays.
                    ctx.request_repaint_after_for(Duration::from_micros(10), viewport);
                }
            }
            match w.step {
                1 if !unseen => {
                    // Above the editor, and put away with it.
                    if let Some(h) = Handle::titled(title, &known) {
                        h.belongs_to(main);
                        w.handle = h;
                        known.push(h);
                    }
                }
                // Filling a screen, it took the keyboard: that of another screen gives it back.
                3 => self.back |= w.place != Place::Here,
                _ => {}
            }
            // Made out of sight, then shown: it never flashes.
            let builder = ViewportBuilder::default().with_title(title).with_decorations(false).with_resizable(false).with_taskbar(false).with_active(w.place == Place::Here).with_visible(w.step > 0 || !cfg!(windows));
            let builder = match w.screen {
                _ if unseen => builder.with_inner_size([1280.0, 720.0]),
                Some((rank, _)) => builder.with_fullscreen(true).with_monitor(rank),
                None => builder.with_fullscreen(true),
            };
            if w.step < 4 {
                w.step += 1;
                ctx.request_repaint();
            }
            let view = w.view.clone();
            ctx.show_viewport_deferred(viewport, crate::robot::hidden(builder), move |ui, class| view.lock().unwrap_or_else(PoisonError::into_inner).show(ui, class));
        }
        if std::mem::take(&mut self.back) && !unseen {
            main.raise();
        }
    }

    /// A screen was unplugged, or changed its size: the picture goes to the one that took its place, if
    /// there is one.
    fn follow_the_screens(&mut self, ctx: &egui::Context) {
        let Some(k) = self.windows.iter().position(|w| w.screen.is_some_and(|(_, s)| windows::rank(&s).is_none())) else { return };
        let place = self.windows.remove(k).place;
        let screen = if place == Place::Here { windows::screen_of(ctx) } else { others(ctx).into_iter().find(|o| o.0 == place).map(|o| o.1) };
        if screen.is_some() {
            self.open(ctx, place, screen);
        }
        ctx.request_repaint();
    }
}

/// The other screen that the keyboard goes to.
fn quick(others: &[(Place, Screen)], last: Option<Place>) -> Option<Place> {
    others.iter().map(|o| o.0).find(|p| Some(*p) == last).or(others.first().map(|o| o.0))
}

/// The screens, those `on` checked.
fn menu(ui: &mut egui::Ui, on: &[Place], last: Option<Place>) -> Option<Place> {
    let mut chosen = None;
    let others = others(ui.ctx());
    let quick = quick(&others, last);
    for place in std::iter::once(Place::Here).chain(others.iter().map(|o| o.0)) {
        let key = match place {
            Place::Here => keys::key_of(Cmd::FullScreen),
            _ if Some(place) == quick => keys::key_of(Cmd::OtherScreen),
            _ => String::new(),
        };
        let mut on = on.contains(&place);
        if ui.checkbox(&mut on, theme::entry(&format!("{}\t{key}", place.label()))).clicked() {
            chosen = Some(place);
            ui.close();
        }
    }
    chosen
}

/// What one of the windows shows, and what was done there since the main one looked.
struct View {
    place: Place,
    blocked: bool,
    seen: Seen,
    /// Where the picture is alone, and the other screen chosen last: for the menu.
    on: Vec<Place>,
    last: Option<Place>,
    close: CloseView,
    /// Where the mouse was, and when it last moved.
    mouse: Option<Pos2>,
    moved: f64,
    /// Width of the picture on the screen, in widths of the project.
    wide: f32,
    /// What is said over the picture, and since when.
    said: Option<(String, f64)>,
    leave: bool,
    chosen: Option<Place>,
    asks: Vec<Ask>,
    relay: Relay,
    asked: Vec<Cmd>,
}

impl View {
    fn show(&mut self, ui: &mut egui::Ui, class: ViewportClass) {
        let ctx = ui.ctx().clone();
        let wide = self.wide;
        let mut area = ui.max_rect();
        if class == ViewportClass::EmbeddedWindow {
            // Within the main window (the bench of the interface).
            area = ui.allocate_exact_size(vec2(480.0, 270.0), Sense::hover()).0;
        } else {
            self.leave |= ctx.input(|i| i.viewport().close_requested());
            if !self.blocked {
                self.leave |= ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
                self.relay.listen(&ctx, Vec::new(), &mut self.asked);
            }
        }
        self.picture(ui, area);
        if self.leave || self.chosen.is_some() || !self.asks.is_empty() || !self.asked.is_empty() || self.relay.has_keys() || wide != self.wide {
            ctx.request_repaint_of(ViewportId::ROOT);
        }
    }

    /// The picture within `area`, and the bar over it; while the editor is asking something, the picture
    /// only, as it is.
    fn picture(&mut self, ui: &mut egui::Ui, area: Rect) {
        let ctx = ui.ctx().clone();
        let blocked = self.blocked;
        ui.painter().rect_filled(area, 0.0, Color32::BLACK);
        let resp = ui.interact(area, ui.scope_id().with("the picture alone"), if blocked { Sense::hover() } else { Sense::click() });
        let now = ctx.input(|i| i.time);
        let bar = Rect::from_center_size(pos2(area.center().x, area.bottom() - UNDER - BAR / 2.0), vec2((area.width() - 2.0 * UNDER).clamp(100.0, LONGEST), BAR));
        let pointer = ctx.input(|i| i.pointer.hover_pos()).filter(|p| area.contains(*p));
        let (busy, turned) = ctx.input(|i| (i.pointer.any_down(), i.smooth_scroll_delta != Vec2::ZERO));
        let on_bar = pointer.is_some_and(|p| bar.contains(p));

        // The system says that the mouse moved when a window comes under it: only a new place counts.
        if let Some(p) = pointer {
            if self.mouse.is_some_and(|m| m.distance(p) > 0.5) || busy || turned {
                self.moved = now;
            }
            self.mouse = Some(p);
        }
        if on_bar || egui::Popup::is_any_open(&ctx) {
            self.moved = now;
        }
        let left = REST - (now - self.moved);
        let up = left > 0.0 && !blocked;
        if up {
            ctx.request_repaint_after_secs(left as f32);
        }

        let (width, height) = (self.seen.size.x.max(1.0), self.seen.size.y.max(1.0));
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        if let [picture] = &self.seen.pictures[..] {
            // On whole pixels: at its own size, it is shown as it is.
            let whole = fitted(area, vec2(width, height), ctx.pixels_per_point());
            self.close.steer(ui, pointer.filter(|_| !on_bar && !blocked), Stage { area, whole, reach: [0.5; 2] }, busy, None);
            let img = self.close.place(whole);
            self.wide = img.width() * ctx.pixels_per_point() / width;
            if let Some((tex, _)) = picture {
                ui.painter().with_clip_rect(area).image(tex.id(), img, uv, Color32::WHITE);
            }
            if !blocked {
                self.close.button(&mut ui.new_child(UiBuilder::new().id_salt("view").max_rect(area)), area);
            }
        } else {
            for (picture, img) in self.seen.pictures.iter().zip(crate::edge_view::places(area, self.seen.pictures.len(), (width, height))) {
                self.wide = img.width() * ctx.pixels_per_point() / width;
                if let Some((tex, _)) = picture {
                    ui.painter().image(tex.id(), img, uv, Color32::WHITE);
                }
            }
        }
        if let Some((text, since)) = &self.said {
            let left = SAID - (now - since);
            if left > 0.0 {
                let text = ui.painter().layout(text.clone(), theme::font(theme::BODY), theme::BRIGHT, area.width() - 80.0);
                let tag = Align2::CENTER_BOTTOM.anchor_size(pos2(area.center().x, bar.top() - 34.0), text.size() + vec2(24.0, 14.0));
                ui.painter().rect(tag, theme::ROUND, theme::POPUP, egui::Stroke::new(1.0, theme::LINE), egui::StrokeKind::Inside);
                ui.painter().galley(tag.min + vec2(12.0, 7.0), text, theme::BRIGHT);
                ctx.request_repaint_after_secs(left as f32);
            } else {
                self.said = None;
            }
        }
        self.leave |= resp.double_clicked();
        resp.context_menu(|ui| {
            self.chosen = menu(ui, &self.on, self.last);
            ui.separator();
            for (text, cmd, ask) in [(tr!("Save the picture as a photo…"), Cmd::SavePhoto, Ask::Photo), (tr!("Copy the picture"), Cmd::CopyPhoto, Ask::Copy)] {
                if ui.add(egui::Button::new(text).shortcut_text(keys::key_of(cmd))).clicked() {
                    self.asks.push(ask);
                    ui.close();
                }
            }
        });
        let shown = ctx.animate_bool_with_time(ui.scope_id().with(("bar", self.place == Place::Here)), up, 0.12);
        if shown > 0.0 {
            let mut child = ui.new_child(UiBuilder::new().id_salt("bar").max_rect(bar.shrink2(vec2(10.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
            child.set_opacity(shown);
            // It has the clicks for itself: a double click there does not leave.
            child.interact(bar, child.scope_id().with("behind"), Sense::click_and_drag());
            child.painter().rect(bar, theme::ROUND, theme::PANEL.gamma_multiply(0.94), egui::Stroke::new(1.0, theme::LINE), egui::StrokeKind::Inside);
            self.bar(&mut child);
        } else if pointer.is_some() && !blocked {
            ctx.set_cursor_icon(CursorIcon::None);
        }
    }

    fn bar(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (at, length, rate, playing) = (self.seen.at, self.seen.length, self.seen.rate, self.seen.playing);
        let key = |text: &str, cmd: Cmd| keys::with_key(text, cmd);
        if theme::transport(ui, icons::TO_START, false, &key(tr!("Start of project"), Cmd::ProjectStart)).clicked() {
            self.asks.push(Ask::Go(Time::ZERO));
        }
        if theme::transport(ui, if playing { icons::PAUSE } else { icons::PLAY }, false, &key(tr!("Play / stop"), keys::play())).clicked() {
            self.asks.push(Ask::Play);
        }
        if theme::transport(ui, icons::TO_END, false, &key(tr!("End of project"), Cmd::ProjectEnd)).clicked() {
            self.asks.push(Ask::Go(length));
        }
        ui.add_space(6.0);
        ui.label(egui::RichText::new(rate.timecode(at)).font(theme::digits(17.0)).color(theme::CURSOR));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add(egui::Button::new(icons::with(icons::SMALLER, keys::key_name(Key::Escape)))).on_hover_text(tr!("Back to the editor (also a double click on the picture)")).clicked() {
                self.leave = true;
            }
            if !windows::other_screens(ui.ctx()).is_empty() {
                let resp = theme::transport(ui, icons::SCREENS, false, tr!("Choose the screen"));
                egui::Popup::menu(&resp).align(egui::RectAlign::TOP_END).show(|ui| self.chosen = self.chosen.or(menu(ui, &self.on, self.last)));
            }
            if theme::transport(ui, icons::CAMERA, false, &key(tr!("Save the picture as a photo…"), Cmd::SavePhoto)).clicked() {
                self.asks.push(Ask::Photo);
            }
            ui.add_space(6.0);
            ui.label(egui::RichText::new(rate.timecode(length)).font(theme::digits(theme::BODY)).color(theme::DIM));
            ui.add_space(6.0);
            if let Some(t) = progress(ui, &self.seen) {
                self.asks.push(Ask::Go(t));
                // Under the mouse at once, before the picture follows.
                self.seen.at = t;
            }
        });
    }
}

/// The largest picture of `size` that fits in `area`, in its middle, on whole pixels.
fn fitted(area: Rect, size: Vec2, scale: f32) -> Rect {
    let room = (area.size() * scale).round();
    let k = (room.x / size.x).min(room.y / size.y);
    let real = (size * k).round();
    let corner = ((room - real) / 2.0).floor();
    Rect::from_min_size(area.min + corner / scale, real / scale)
}

/// The time at `x` of a line that goes from `left` to `right`, on a frame.
fn time_at(x: f32, (left, right): (f32, f32), length: Time, rate: FrameRate) -> Time {
    let share = f64::from(((x - left) / (right - left).max(1.0)).clamp(0.0, 1.0));
    rate.time_of_frame(rate.frame_at(length.scale(share))).min(length)
}

/// The place in the project, in the room that is left: a click or a drag goes there.
fn progress(ui: &mut egui::Ui, seen: &Seen) -> Option<Time> {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(20.0), BAR), Sense::click_and_drag());
    let lane = rect.shrink2(vec2(6.0, 0.0));
    let share = if seen.length > Time::ZERO { (seen.at.seconds() / seen.length.seconds()).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let held = resp.is_pointer_button_down_on();
    let line = |to: f32, h: f32| Rect::from_min_max(pos2(lane.left(), lane.center().y - h / 2.0), pos2(to, lane.center().y + h / 2.0));
    let thick = if held || resp.hovered() { 6.0 } else { 4.0 };
    let x = lane.left() + share * lane.width();
    ui.painter().rect_filled(line(lane.right(), thick), 0.0, theme::FIELD);
    ui.painter().rect_filled(line(x, thick), 0.0, theme::ACCENT);
    ui.painter().rect_filled(Rect::from_center_size(pos2(x, lane.center().y), vec2(4.0, 16.0)), 1.0, theme::BRIGHT);
    let pointed = resp.hover_pos().or(resp.interact_pointer_pos())?;
    let t = time_at(pointed.x, (lane.left(), lane.right()), seen.length, seen.rate);
    // Where a click goes, above the line.
    let text = ui.painter().layout_no_wrap(seen.rate.timecode(t), theme::digits(theme::BODY), theme::BRIGHT);
    let tag = Align2::CENTER_BOTTOM.anchor_size(pos2(pointed.x.clamp(lane.left(), lane.right()), rect.top() - 6.0), text.size() + vec2(12.0, 6.0));
    let above = ui.ctx().layer_painter(ui.layer_id());
    above.rect_filled(tag, theme::ROUND, theme::POPUP);
    above.galley(tag.min + vec2(6.0, 3.0), text, theme::BRIGHT);
    held.then_some(t).filter(|t| *t != seen.at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: FrameRate = FrameRate::FPS_30;

    /// The screen, as egui sees it: 1280 × 720 points.
    const SCREEN: Vec2 = vec2(1280.0, 720.0);

    type Callback = Arc<dyn Fn(&mut egui::Ui) + Send + Sync>;

    struct Bench {
        ctx: egui::Context,
        full: FullScreen,
        relay: Relay,
        seen: Seen,
        /// The window of the picture, and how many times it was drawn.
        window: Option<(ViewportId, Callback)>,
        drawn: usize,
        /// The windows to draw again, and in how long (seconds); then, for that of the picture, when.
        again: Arc<Mutex<Vec<(ViewportId, f64)>>>,
        due: f64,
        /// The commands of the keyboard, and what the bar asked.
        run: Vec<Cmd>,
        asks: Vec<Ask>,
        time: f64,
        cursor: CursorIcon,
    }

    impl Bench {
        fn new() -> Bench {
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            ctx.set_embed_viewports(false);
            let again: Arc<Mutex<Vec<(ViewportId, f64)>>> = Default::default();
            let list = again.clone();
            ctx.set_request_repaint_callback(move |info| list.lock().unwrap().push((info.viewport_id, info.delay.as_secs_f64())));
            let seen = Seen { pictures: vec![None], size: vec2(1920.0, 1080.0), at: Time::from_seconds(2.0), length: Time::from_seconds(10.0), rate: RATE, playing: false };
            Bench { ctx, full: FullScreen::default(), relay: Relay::default(), seen, window: None, drawn: 0, again, due: f64::INFINITY, run: Vec::new(), asks: Vec::new(), time: 0.0, cursor: CursorIcon::Default }
        }

        fn input(&self, id: ViewportId, events: Vec<egui::Event>) -> egui::RawInput {
            let ids = [Some(ViewportId::ROOT), self.window.as_ref().map(|w| w.0)];
            let viewports = ids.into_iter().flatten().map(|i| (i, Default::default())).collect();
            egui::RawInput { viewport_id: id, viewports, time: Some(self.time), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SCREEN)), events, ..Default::default() }
        }

        /// A sixtieth of a second later: what happens in the window of the picture, then a frame of the
        /// editor.
        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 1.0 / 60.0;
            let ctx = self.ctx.clone();
            if let Some((id, draw)) = self.window.clone() {
                if self.due <= self.time || !events.is_empty() {
                    self.drawn += 1;
                    self.due = f64::INFINITY;
                    self.cursor = ctx.run_ui(self.input(id, events), |ui| draw(ui)).platform_output.cursor_icon;
                }
            }
            let mut raw = self.input(ViewportId::ROOT, Vec::new());
            self.full.listen(&mut self.relay, &mut self.run);
            self.relay.deliver(&ctx, &mut raw, false);
            let Bench { full, run, asks, seen, .. } = self;
            let out = ctx.run_ui(raw, |ui| {
                let ctx = ui.ctx().clone();
                for &(chord, cmd) in keys::bindings().iter() {
                    run.extend(vec![cmd; keys::pressed(&ctx, chord, !cmd.keep_event(), cmd.repeats())]);
                }
                asks.extend(full.asks(&ctx));
                full.show(&ctx, Handle::default(), false, seen);
            });
            self.window = out.viewport_output.into_iter().find_map(|(id, v)| Some((id, v.viewport_ui_cb?)));
            let asked = std::mem::take(&mut *self.again.lock().unwrap());
            self.due = asked.into_iter().filter(|a| self.window.as_ref().is_some_and(|w| w.0 == a.0)).map(|a| self.time + a.1).fold(self.due, f64::min);
        }

        fn rest(&mut self, seconds: f64) {
            self.time += seconds;
            (0..20).for_each(|_| self.frame(Vec::new()));
        }

        fn click(&mut self, p: Pos2) {
            self.frame(moved(p));
            self.frame(button(p, true));
            self.frame(button(p, false));
        }
    }

    fn moved(p: Pos2) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(p)]
    }

    fn button(pos: Pos2, pressed: bool) -> Vec<egui::Event> {
        vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]
    }

    fn key(key: Key) -> Vec<egui::Event> {
        [true, false].map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() }).to_vec()
    }

    #[test]
    fn the_keys_are_those_of_the_editor_and_escape_comes_back() {
        let mut b = Bench::new();
        b.full.toggle(&b.ctx.clone(), Place::Here);
        b.rest(0.0);
        assert!(b.full.is_here());
        b.frame(key(Key::Space));
        b.frame(key(Key::F11));
        b.rest(0.0);
        assert_eq!(b.run, [Cmd::PlayStop, Cmd::FullScreen]);
        b.frame(key(Key::Escape));
        b.rest(0.0);
        assert!(!b.full.is_on());
        // It stops nothing on its way out.
        assert_eq!(b.run.len(), 2);
    }

    #[test]
    fn it_is_drawn_when_what_it_shows_changes_and_not_with_the_editor() {
        let mut b = Bench::new();
        b.full.toggle(&b.ctx.clone(), Place::Here);
        // The bar has gone.
        b.rest(0.0);
        b.rest(REST);
        b.rest(1.0);
        let before = b.drawn;
        b.rest(0.0);
        assert_eq!(b.drawn, before, "the editor may be drawn twenty times without it");
        b.seen.at = RATE.time_of_frame(61);
        b.rest(0.0);
        assert_eq!(b.drawn, before + 1, "once for a new frame");
        b.seen.playing = true;
        b.rest(0.0);
        assert_eq!(b.drawn, before + 2);
    }

    #[test]
    fn the_bar_comes_with_the_mouse_and_goes_when_it_rests() {
        let mut b = Bench::new();
        // Over the editor, it is there at first.
        b.full.toggle(&b.ctx.clone(), Place::Here);
        b.rest(0.0);
        b.frame(moved(pos2(300.0, 200.0)));
        b.rest(0.0);
        assert_ne!(b.cursor, CursorIcon::None);
        b.rest(REST);
        assert_eq!(b.cursor, CursorIcon::None, "nothing over the picture, not even the mouse");
        b.frame(moved(pos2(302.0, 200.0)));
        b.rest(0.0);
        assert_ne!(b.cursor, CursorIcon::None);
        // On the bar, it stays.
        b.frame(moved(pos2(640.0, SCREEN.y - UNDER - 4.0)));
        b.rest(3.0 * REST);
        assert_ne!(b.cursor, CursorIcon::None);
    }

    #[test]
    fn a_click_on_the_line_goes_there_and_two_on_the_picture_come_back() {
        let mut b = Bench::new();
        b.full.toggle(&b.ctx.clone(), Place::Here);
        b.rest(0.0);
        let y = SCREEN.y - UNDER - BAR / 2.0;
        b.click(pos2(640.0, y));
        let Some(Ask::Go(t)) = b.asks.first().copied() else { panic!("{:?}", b.asks) };
        assert!((2.5..7.5).contains(&t.seconds()), "{t:?}");
        assert_eq!(RATE.time_of_frame(RATE.frame_at(t)), t, "on a frame");
        // Twice on the bar is not twice on the picture.
        b.click(pos2(640.0, y));
        assert!(b.full.is_here());
        b.rest(1.0);
        b.click(pos2(640.0, 200.0));
        b.click(pos2(640.0, 200.0));
        b.rest(0.0);
        assert!(!b.full.is_on());
    }

    #[test]
    fn the_picture_is_as_large_as_it_can_be_on_whole_pixels() {
        let screen = |w: f32, h: f32, scale: f32| Rect::from_min_size(Pos2::ZERO, vec2(w, h) / scale);
        // At its own size, it is where the pixels are.
        assert_eq!(fitted(screen(1920.0, 1080.0, 1.0), vec2(1920.0, 1080.0), 1.0), screen(1920.0, 1080.0, 1.0));
        // Upright on a wide screen, and wide on another.
        let upright = fitted(screen(1920.0, 1080.0, 1.25), vec2(1080.0, 1920.0), 1.25);
        let pixels = Rect::from_min_max((upright.min.to_vec2() * 1.25).to_pos2(), (upright.max.to_vec2() * 1.25).to_pos2());
        assert!((pixels.height() - 1080.0).abs() < 0.01 && (pixels.width() - 608.0).abs() < 0.01 && (pixels.left() - 656.0).abs() < 0.01, "{pixels:?}");
        let wide = fitted(screen(2560.0, 1440.0, 1.0), vec2(1280.0, 536.0), 1.0);
        assert_eq!((wide.width(), wide.height(), wide.top()), (2560.0, 1072.0, 184.0));
    }

    #[test]
    fn the_line_goes_from_the_first_frame_to_the_end() {
        let length = Time::from_seconds(10.0);
        for (x, t) in [(-50.0, 0.0), (100.0, 0.0), (300.0, 5.0), (500.0, 10.0), (900.0, 10.0)] {
            assert_eq!(time_at(x, (100.0, 500.0), length, RATE), Time::from_seconds(t), "{x}");
        }
        assert_eq!(time_at(0.0, (0.0, 0.0), Time::ZERO, RATE), Time::ZERO);
    }

    #[test]
    fn the_other_screen_is_kept_and_what_opens_a_panel_leaves() {
        for place in [Place::There(Beside::Left, 0), Place::There(Beside::Right, 0), Place::There(Beside::Above, 1), Place::There(Beside::Below, 3)] {
            assert_eq!(Place::read(&place.write()), Some(place));
        }
        assert_eq!((Place::Here.write(), Place::read(""), Place::read("left"), Place::read("under,0"), Place::read("left,99")), (String::new(), None, None, None, None));
        for cmd in [Cmd::PlayStop, Cmd::FrameRight, Cmd::Marker, Cmd::Save, Cmd::SavePhoto, Cmd::Undo, Cmd::Split] {
            assert!(!needs_the_editor(cmd), "{cmd:?}");
        }
        for cmd in [Cmd::GoTo, Cmd::Find, Cmd::Export, Cmd::ShowColor, Cmd::Help, Cmd::Record, Cmd::Open] {
            assert!(needs_the_editor(cmd), "{cmd:?}");
        }
    }
}
