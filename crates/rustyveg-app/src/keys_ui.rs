//! The keyboard shortcuts on screen: the window that lists them and changes them (F1), and the
//! question of the first start (which editor do your hands know?).
//!
//! A key is changed in place: a click on it, then the new one is typed. The command that had it
//! loses it, and the window says so, with a button to undo. While a key is awaited, no shortcut
//! answers ([`keys::hold`]) and [`KeysWindow::listen`] takes the keyboard before anything else.

use eframe::egui::{self, Align2, Event, Key, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::tr;

use crate::keys::{self, Choice, Chord, Cmd, Profile, Section};
use crate::{icons, theme};

/// Beyond that many keys for one command, no more can be added.
const MOST_KEYS: usize = 4;

/// A key awaited: for `cmd`, in place of `old` or beside the others.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Asked {
    cmd: Cmd,
    old: Option<Chord>,
}

/// What the last change did, and the shortcuts before it.
struct Told {
    text: String,
    before: Option<Choice>,
}

#[derive(Default)]
pub struct KeysWindow {
    pub open: bool,
    find: String,
    asked: Option<Asked>,
    told: Option<Told>,
    /// First start: the profile lit in the question.
    first: Option<Profile>,
}

impl KeysWindow {
    /// `first`: nothing was ever set in this editor, it asks for the shortcuts.
    pub fn new(first: bool) -> KeysWindow {
        KeysWindow { first: first.then_some(Profile::Vegas), ..Default::default() }
    }

    /// Does the question of the first start wait for its answer?
    pub fn asks(&self) -> bool {
        self.first.is_some()
    }

    /// While a key is awaited, takes the keyboard, before anything else sees it. Returns the
    /// shortcuts if they changed.
    pub fn listen(&mut self, ctx: &egui::Context, now: &Choice) -> Option<Choice> {
        let asked = self.asked?;
        let mut typed = None;
        ctx.input_mut(|i| {
            let m = i.modifiers;
            i.events.retain(|e| {
                let chord = match e {
                    Event::Key { key, physical_key, pressed: true, modifiers, repeat, .. } => (!repeat).then(|| Chord::typed(*key, *physical_key, *modifiers)),
                    // Windows makes one of Shift+Delete too.
                    Event::Cut if m.shift && !m.ctrl => Some(Chord::typed(Key::Delete, None, m)),
                    Event::Cut => Some(Chord::typed(Key::X, None, m)),
                    Event::Copy => Some(Chord::typed(Key::C, None, m)),
                    Event::Paste(_) => Some(Chord::typed(Key::V, None, m)),
                    Event::Text(_) => None,
                    _ => return true,
                };
                typed = typed.or(chord);
                false
            });
        });
        let chord = typed?;
        self.asked = None;
        keys::hold(ctx, false);
        if chord == Chord::typed(Key::Escape, None, egui::Modifiers::NONE) {
            return None;
        }
        self.give(asked, chord, now)
    }

    fn give(&mut self, Asked { cmd, old }: Asked, chord: Chord, now: &Choice) -> Option<Choice> {
        let key = chord.label();
        if chord.is_fixed() {
            self.told = Some(Told { text: tr!("{key} does the same in every profile: it stays as it is.", key = key), before: None });
            return None;
        }
        let loser = now.owner(chord, cmd).filter(|o| *o != cmd);
        let mut next = now.clone();
        next.give(cmd, chord, old);
        if next == *now {
            return None;
        }
        let text = match loser {
            Some(o) => tr!("{key} is now for “{new}”. “{old}” no longer has it.", key = key, new = cmd.label(), old = o.label()),
            None => tr!("{key} is now for “{new}”.", key = key, new = cmd.label()),
        };
        self.told = Some(Told { text, before: Some(now.clone()) });
        Some(next)
    }

    fn close(&mut self, ctx: &egui::Context) {
        self.open = false;
        self.stop_asking(ctx);
        self.told = None;
    }

    /// Esc, or the cross.
    pub fn escape(&mut self, ctx: &egui::Context) -> bool {
        let was = self.open;
        self.close(ctx);
        was
    }

    fn stop_asking(&mut self, ctx: &egui::Context) {
        if self.asked.take().is_some() {
            keys::hold(ctx, false);
        }
    }

    fn ask(&mut self, ctx: &egui::Context, asked: Asked) {
        // Nothing else takes what is typed next.
        ctx.memory_mut(|m| m.stop_text_input());
        keys::hold(ctx, true);
        self.asked = Some(asked);
        self.told = None;
    }

    /// The window of F1. `mouse`: what the mouse does, in lines. Returns the shortcuts if they
    /// changed.
    pub fn show(&mut self, ctx: &egui::Context, now: &Choice, mouse: impl FnOnce() -> Vec<String>) -> Option<Choice> {
        if !self.open {
            self.stop_asking(ctx);
            return None;
        }
        let screen = ctx.viewport_rect();
        let before = self.asked;
        let (mut closed, mut next, mut row) = (false, None, Rect::NOTHING);
        egui::Window::new(tr!("Keyboard and mouse shortcuts"))
            .title_bar(false)
            .default_size([860.0, (screen.height() - 140.0).min(720.0)])
            .min_width(520.0)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(screen.center())
            .show(ctx, |ui| {
                closed = theme::window_head(ui, icons::HELP, tr!("Keyboard and mouse shortcuts"), true);
                next = self.top(ui, now);
                ui.add_space(4.0);
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    let changed = self.list(ui, now, &mut row);
                    next = next.take().or(changed);
                    let lines = mouse();
                    let words = self.words();
                    let lines: Vec<&String> = lines.iter().filter(|l| found(&words, l, &[])).collect();
                    if !lines.is_empty() {
                        theme::section(ui, tr!("Mouse"));
                        for line in lines {
                            ui.label(line);
                        }
                    }
                });
            });
        // A click elsewhere, or another program: the key is no longer awaited.
        let elsewhere = ctx.input(|i| i.events.contains(&Event::WindowFocused(false)) || i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !row.contains(p)));
        if elsewhere && before.is_some() && before == self.asked {
            self.stop_asking(ctx);
        }
        if closed {
            self.close(ctx);
        }
        next
    }

    /// The profile, the search, and what the last change did.
    fn top(&mut self, ui: &mut egui::Ui, now: &Choice) -> Option<Choice> {
        let mut next = None;
        ui.horizontal(|ui| {
            ui.label(tr!("Keys as in"));
            let mut profile = now.profile;
            if theme::choice(ui, &mut profile, &Profile::ALL.map(|p| (p, p.name(), ""))) {
                let mut c = now.clone();
                c.profile = profile;
                next = Some(c);
                self.told = None;
                self.stop_asking(ui.ctx());
            }
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let changed = now.count() > 0;
            let back = tr!("Back to the keys of {editor}", editor = now.profile.name());
            let room = ui.available_width() - if changed { theme::button_width(ui, &back) + ui.spacing().item_spacing.x } else { 0.0 };
            theme::search(ui, &mut self.find, tr!("A command, or a key"), room);
            if changed && ui.button(back.as_str()).on_hover_text(tr!("Forgets the keys you changed in this profile")).clicked() {
                let mut c = now.clone();
                c.reset(None);
                self.told = Some(Told { text: tr!("The keys are those of {editor} again.", editor = now.profile.name()), before: Some(now.clone()) });
                self.stop_asking(ui.ctx());
                next = Some(c);
            }
        });
        ui.horizontal(|ui| {
            ui.set_min_height(theme::ROW);
            let undo = self.told.as_ref().is_some_and(|t| t.before.is_some());
            match &self.told {
                Some(t) => {
                    let room = ui.available_width() - if undo { theme::button_width(ui, tr!("Undo")) + ui.spacing().item_spacing.x } else { 0.0 };
                    let text = theme::cut(ui.painter(), &t.text, theme::font(theme::BODY), theme::MARK, room);
                    ui.label(text).on_hover_text(&t.text);
                }
                None => drop(theme::line(ui, theme::note(tr!("Click a key to change it, + to give one more. Numpad: with Num Lock on.")))),
            }
            if undo && ui.button(tr!("Undo")).clicked() {
                next = self.told.take().and_then(|t| t.before);
            }
        });
        if keys::azerty() {
            ui.label(theme::note(tr!("AZERTY keyboard: keys are taken by their position on the keyboard; [ = ^, ] = $, \\ = *, ` = ², digits without Shift.")));
        }
        next
    }

    fn words(&self) -> Vec<String> {
        self.find.to_lowercase().split_whitespace().map(str::to_owned).collect()
    }

    /// All the commands, by section. `asked`: receives the row where a key is awaited.
    fn list(&mut self, ui: &mut egui::Ui, now: &Choice, asked: &mut Rect) -> Option<Choice> {
        let words = self.words();
        let table = now.table();
        let of = |cmd: Cmd| -> Vec<Chord> { table.iter().filter(|b| b.1 == cmd).map(|b| b.0).collect() };
        let mut next = None;
        for section in Section::ALL {
            let mut rows: Vec<(Cmd, Vec<Chord>)> = Cmd::ALL.iter().filter(|c| c.section() == section).map(|c| (*c, of(*c))).collect();
            rows.retain(|(cmd, keys)| found(&words, cmd.label(), &keys.iter().map(|c| c.label()).collect::<Vec<_>>()));
            // Those that cannot be changed, on a line of their own.
            let mut fixed: Vec<(String, &str)> = Vec::new();
            if section == Section::Cursor {
                fixed.push((tr!("1 … 9, 0 (not the numpad)").to_owned(), Cmd::GoToMarker(1).label()));
            }
            if section == Section::Playback {
                fixed.push(("J / K / L".to_owned(), tr!("Shuttle: L = forward, J = reverse (each press doubles the speed, up to ×8), K = pause; hold K + J or L = slow motion")));
            }
            fixed.retain(|(keys, what)| found(&words, what, std::slice::from_ref(keys)));
            if rows.is_empty() && fixed.is_empty() {
                continue;
            }
            theme::section(ui, section.title());
            ui.spacing_mut().item_spacing.y = 0.0;
            for (n, (cmd, keys)) in rows.iter().enumerate() {
                let Some((rect, mut right)) = line(ui, n, cmd.label()) else { continue };
                if self.asked.is_some_and(|a| a.cmd == *cmd) {
                    *asked = rect;
                }
                let near = ui.rect_contains_pointer(rect);
                if let Some(c) = self.keys(&mut right, *cmd, keys, now, near) {
                    next = Some(c);
                }
            }
            for (n, (keys, what)) in fixed.iter().enumerate() {
                if let Some((_, mut right)) = line(ui, rows.len() + n, what) {
                    chip(&mut right, keys, Look::Fixed).on_hover_text(tr!("The same in every profile"));
                }
            }
            ui.add_space(8.0);
        }
        next
    }

    /// The keys of a command, with what changes them. `near`: the mouse is on its line, which then
    /// offers to add one.
    fn keys(&mut self, ui: &mut egui::Ui, cmd: Cmd, list: &[Chord], now: &Choice, near: bool) -> Option<Choice> {
        let mut next = None;
        let here = self.asked.filter(|a| a.cmd == cmd);
        let waiting = |ui: &mut egui::Ui| chip(ui, tr!("Type the new key…"), Look::Asked).on_hover_text(tr!("With Ctrl, Alt or Shift held if you want. Esc: leave it as it is"));
        for &chord in list {
            if here.is_some_and(|a| a.old == Some(chord)) {
                waiting(ui);
                if theme::tool(ui, icons::TRASH, tr!("Take this key away from it")).clicked() {
                    let mut c = now.clone();
                    c.remove(cmd, chord);
                    self.stop_asking(ui.ctx());
                    self.told = Some(Told { text: tr!("“{command}” no longer has {key}.", command = cmd.label(), key = chord.label()), before: Some(now.clone()) });
                    next = Some(c);
                }
            } else if chord.is_fixed() {
                chip(ui, &chord.label(), Look::Fixed).on_hover_text(tr!("The same in every profile"));
            } else if chip(ui, &chord.label(), Look::Key).on_hover_text(tr!("Click, then type another key")).clicked() {
                self.ask(ui.ctx(), Asked { cmd, old: Some(chord) });
            }
        }
        if here.is_some_and(|a| a.old.is_none()) {
            waiting(ui);
        } else if here.is_none() && (near || list.is_empty()) && list.len() < MOST_KEYS && theme::tool(ui, icons::PLUS, tr!("One more key for it")).clicked() {
            self.ask(ui.ctx(), Asked { cmd, old: None });
        }
        if here.is_some() && theme::tool(ui, icons::CLOSE, tr!("Leave it as it is")).clicked() {
            self.stop_asking(ui.ctx());
        }
        if here.is_none() && now.changed(cmd) && theme::tool(ui, icons::RESET, tr!("Back to its keys in {editor}", editor = now.profile.name())).clicked() {
            let mut c = now.clone();
            c.reset(Some(cmd));
            self.told = Some(Told { text: tr!("“{command}” has its first keys again.", command = cmd.label()), before: Some(now.clone()) });
            next = Some(c);
        }
        next
    }

    /// The question of the first start. Returns the shortcuts once it is answered; closing it
    /// keeps those of Vegas.
    pub fn welcome(&mut self, ctx: &egui::Context) -> Option<Choice> {
        let lit = self.first.as_mut()?;
        let mut start = false;
        let modal = egui::Modal::new(egui::Id::unique("which shortcuts")).show(ctx, |ui| {
            ui.set_width(600.0);
            theme::title(ui, icons::HELP, tr!("Which editor do you know?"), "");
            ui.label(tr!("Rustyveg will use the same keyboard shortcuts."));
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for pair in Profile::ALL.chunks(2) {
                ui.horizontal(|ui| {
                    for profile in pair {
                        let r = card(ui, *profile, *lit == *profile);
                        if r.clicked() || r.double_clicked() {
                            *lit = *profile;
                        }
                        start |= r.double_clicked();
                    }
                });
            }
            ui.label(theme::note(tr!("New to editing? Keep Vegas Pro. F1 shows all the keys, at any time: it changes them one by one, or takes those of another editor.")));
            theme::buttons(ui, |ui| start |= theme::main_button(ui, true, tr!("Start editing")).clicked());
        });
        let (enter, step) = ctx.input_mut(|i| {
            let mut tap = |key| i.consume_key(egui::Modifiers::NONE, key);
            let step = [(Key::ArrowLeft, 3), (Key::ArrowRight, 1), (Key::ArrowUp, 2), (Key::ArrowDown, 2)].into_iter().map(|(key, n)| if tap(key) { n } else { 0 }).sum::<usize>();
            (tap(Key::Enter), step)
        });
        *lit = Profile::ALL[(Profile::ALL.iter().position(|p| p == lit).unwrap_or(0) + step) % Profile::ALL.len()];
        if start || enter {
            return self.first.take().map(Choice::of);
        }
        if modal.should_close() {
            self.first = None;
            return Some(Choice::default());
        }
        None
    }
}

/// Is every word in the text or in one of the keys?
fn found(words: &[String], text: &str, keys: &[String]) -> bool {
    let (text, keys): (String, Vec<String>) = (text.to_lowercase(), keys.iter().map(|k| k.to_lowercase()).collect());
    words.iter().all(|w| text.contains(w) || keys.iter().any(|k| k == w || w.len() > 1 && k.contains(w.as_str())))
}

/// One line of the list, the `n`-th of its section: its text on the left; returns its place, and
/// the right of it. `None` if it is out of sight.
fn line(ui: &mut egui::Ui, n: usize, text: &str) -> Option<(Rect, egui::Ui)> {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW + 4.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    if n % 2 == 1 {
        ui.painter().rect_filled(rect, theme::ROUND, ui.visuals().faint_bg_color);
    }
    let middle = rect.left() + rect.width() * 0.56;
    let place = Rect::from_min_max(rect.min + vec2(6.0, 0.0), pos2(middle - 8.0, rect.bottom()));
    let galley = theme::cut(ui.painter(), text, theme::font(theme::BODY), theme::TEXT, place.width());
    let cut = galley.elided;
    ui.painter().galley(pos2(place.left(), place.center().y - galley.size().y / 2.0), galley, theme::TEXT);
    if cut {
        ui.interact(place, ui.scope_id().with(("shortcut", text)), Sense::hover()).on_hover_text(text);
    }
    let right = Rect::from_min_max(pos2(middle, rect.top()), rect.max);
    let mut right = ui.new_child(egui::UiBuilder::new().id_salt(("keys of", text)).max_rect(right).layout(egui::Layout::left_to_right(egui::Align::Center)));
    right.spacing_mut().item_spacing.x = 4.0;
    Some((rect, right))
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Key,
    /// Cannot be changed.
    Fixed,
    /// The next key typed takes its place.
    Asked,
}

/// A key, drawn as one.
fn chip(ui: &mut egui::Ui, text: &str, look: Look) -> egui::Response {
    let color = if look == Look::Fixed { theme::DIM } else { theme::BRIGHT };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::font(theme::SMALL + 0.5), color);
    let (rect, resp) = ui.allocate_exact_size(vec2((galley.size().x + 14.0).max(24.0), theme::ROW - 2.0), if look == Look::Key { Sense::click() } else { Sense::hover() });
    let (fill, edge) = match look {
        Look::Fixed => (egui::Color32::TRANSPARENT, theme::LINE),
        Look::Asked => (theme::CHOSEN, theme::ACCENT),
        Look::Key if resp.is_pointer_button_down_on() => (theme::PRESSED, theme::EDGE),
        Look::Key if resp.hovered() => (theme::HOVER, theme::ACCENT),
        Look::Key => (theme::RAISED, theme::EDGE),
    };
    ui.painter().rect(rect, theme::ROUND, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    if look == Look::Key { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp }
}

/// An editor in the question of the first start, with a few of its keys.
fn card(ui: &mut egui::Ui, profile: Profile, lit: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(296.0, 104.0), Sense::click());
    let (fill, edge) = match (lit, resp.hovered()) {
        (true, _) => (theme::faded(theme::CHOSEN, 0.35), theme::ACCENT),
        (_, true) => (theme::HOVER, theme::EDGE),
        _ => (theme::RAISED, theme::EDGE),
    };
    let p = ui.painter_at(rect);
    p.rect(rect, theme::ROUND, fill, Stroke::new(if lit { 1.5 } else { 1.0 }, edge), StrokeKind::Inside);
    p.text(rect.left_top() + vec2(12.0, 17.0), Align2::LEFT_CENTER, profile.name(), theme::bold(14.5), theme::BRIGHT);
    let choice = Choice::of(profile);
    let samples = [(tr!("Split at the cursor"), Cmd::Split), (tr!("Delete and close the gap"), Cmd::RippleDelete), (tr!("Snapping"), Cmd::Snapping)];
    for (n, (text, cmd)) in samples.into_iter().enumerate() {
        let y = rect.top() + 43.0 + 20.0 * n as f32;
        let key = choice.keys(cmd).first().map_or(String::new(), |c| c.label());
        let key = p.layout_no_wrap(key, theme::font(theme::BODY), theme::BRIGHT);
        let text = theme::cut(&p, text, theme::font(theme::BODY), theme::DIM, rect.width() - 36.0 - key.size().x);
        p.galley(pos2(rect.left() + 12.0, y - text.size().y / 2.0), text, theme::DIM);
        p.galley(pos2(rect.right() - 12.0 - key.size().x, y - key.size().y / 2.0), key, theme::BRIGHT);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
