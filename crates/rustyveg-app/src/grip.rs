//! How things are taken with the mouse: a point, a keyframe, a frame, a clip follow it as soon as it
//! moves, by one pixel if that is all it does.
//!
//! Three things used to hold them back, then let go all at once:
//!
//! - the interface waits for 6 px before it takes a press for a drag, not for a click. Here, that
//!   distance melts away while the button is held ([`WAIT`]): a quick click may tremble, a held
//!   button may not. What is moved finely says so when it is pressed: [`point`], or [`body`] where a
//!   click means something else;
//! - a handle taken beside its middle went under the mouse. Each one now keeps the distance it was
//!   taken at (where it is drawn, not here);
//! - the magnets held what was already on them. They now get their strength as the mouse goes away
//!   from where it pressed: [`pull`].
//!
//! The menu's "Hold before moving" brings the wait and the magnets back as they were
//! ([`set_hold`]).

use std::ops::RangeInclusive;

use eframe::egui::emath::Numeric;
use eframe::egui::style::HandleShape;
use eframe::egui::{self, Context, Event, PointerButton, Pos2, RawInput, Rect, Response, Slider, Ui, Vec2, ViewportId, pos2, vec2};

/// How far (px) the mouse may go during a click, as egui has it.
const CLICK: f32 = 6.0;
/// How long after the press that distance has melted away (s): a click is shorter.
const WAIT: f64 = 0.2;
/// What is left of it (px) for what a slow click must not move.
const BODY: f32 = 2.0;
/// Any move at all.
const NONE: f32 = 1e-3;

/// What is held, since when and from where.
#[derive(Clone, Copy, Debug)]
struct Held {
    window: ViewportId,
    from: Pos2,
    since: f64,
    rest: f32,
    last: Pos2,
    /// The farthest the mouse has been, along each axis.
    reach: Vec2,
}

/// The handle of a slider under the mouse, and its middle.
#[derive(Clone, Copy, Debug)]
struct Knob {
    window: ViewportId,
    place: Rect,
    middle: f32,
}

/// A slider held `by` px beside the middle of its handle: it is told of a mouse on that middle.
#[derive(Clone, Copy, Debug)]
struct Beside {
    window: ViewportId,
    by: f32,
    from: Pos2,
    moved: bool,
}

#[derive(Default)]
struct Grip {
    hold: bool,
    held: Option<Held>,
    knob: Option<Knob>,
    beside: Option<Beside>,
}

impl Grip {
    /// The mouse on the middle of the handle it holds.
    fn on_the_middle(&mut self, window: ViewportId, events: &mut [Event]) {
        let knob = self.knob.take_if(|k| k.window == window);
        for e in events {
            match e {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } => {
                    self.beside = knob.filter(|k| k.place.contains(*pos)).map(|k| Beside { window, by: k.middle - pos.x, from: *pos, moved: false });
                    pos.x += self.beside.map_or(0.0, |b| b.by);
                }
                // Wherever it is let go, nothing is held any more.
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. } => {
                    pos.x += self.beside.take().filter(|b| b.window == window).map_or(0.0, |b| b.by);
                }
                Event::PointerMoved(pos) => {
                    if let Some(b) = self.beside.as_mut().filter(|b| b.window == window) {
                        b.moved |= *pos != b.from;
                        pos.x += b.by;
                    }
                }
                _ => {}
            }
        }
    }
}

/// How far the mouse may go, `age` seconds after the press, before it moves what it holds.
fn slack(age: f64, rest: f32) -> f32 {
    (CLICK * (1.0 - age / WAIT) as f32).clamp(rest.max(NONE), CLICK)
}

impl egui::Plugin for Grip {
    fn debug_name(&self) -> &'static str {
        "grip"
    }

    fn input_hook(&mut self, ctx: &Context, input: &mut RawInput) {
        self.on_the_middle(input.viewport_id, &mut input.events);
        let mut click = CLICK;
        if let Some(h) = self.held.as_mut().filter(|h| h.window == input.viewport_id) {
            if input.events.iter().any(|e| matches!(e, Event::PointerButton { .. })) {
                self.held = None;
            } else {
                let mut moved = false;
                for e in &input.events {
                    if let Event::PointerMoved(p) = e {
                        (h.last, moved) = (*p, true);
                        let d = (*p - h.from).abs();
                        h.reach = h.reach.max(d);
                    }
                }
                let age = input.time.map_or(0.0, |t| t - h.since);
                if !self.hold && h.last.distance(h.from) > slack(age, h.rest) {
                    click = NONE;
                    // The mouse stopped before the wait was over: what it did counts all the same.
                    if !moved {
                        input.events.push(Event::PointerMoved(h.last));
                    }
                }
            }
        }
        // Read at the start of each pass, by every window: the other presses keep theirs.
        ctx.options_mut(|o| o.input_options.max_click_dist = click);
    }
}

pub fn install(ctx: &Context, hold: bool) {
    ctx.add_plugin(Grip::default());
    set_hold(ctx, hold);
}

/// Whether what is taken waits until the mouse has clearly moved.
pub fn holds(ctx: &Context) -> bool {
    ctx.with_plugin(|g: &mut Grip| g.hold).unwrap_or(false)
}

pub fn set_hold(ctx: &Context, on: bool) {
    ctx.with_plugin(|g: &mut Grip| g.hold = on);
}

/// `resp` moves something, and nothing else: it follows the mouse at once.
pub fn point(resp: &Response) {
    take(resp, 0.0);
}

/// `resp` moves something, but a click on it does something else (a clip: the cursor goes there):
/// a slow click may still tremble a little.
pub fn body(resp: &Response) {
    take(resp, BODY);
}

fn take(resp: &Response, rest: f32) {
    if !resp.is_pointer_button_down_on() {
        return;
    }
    let ctx = &resp.ctx;
    let (from, since, last, primary) = ctx.input(|i| (i.pointer.press_origin(), i.pointer.press_start_time(), i.pointer.latest_pos(), i.pointer.primary_down()));
    // The other buttons open menus, however long they are held.
    let (Some(from), Some(since), true) = (from, since, primary) else { return };
    let window = ctx.viewport_id();
    let new = ctx.with_plugin(|g: &mut Grip| {
        let same = g.held.is_some_and(|h| h.window == window && h.since == since && h.from == from);
        if !same {
            let last = last.unwrap_or(from);
            g.held = Some(Held { window, from, since, rest, last, reach: (last - from).abs() });
        }
        !same
    });
    if new == Some(true) {
        ctx.request_repaint_after_secs(WAIT as f32 + 0.005);
    }
}

/// Where the mouse presses `resp`, the moment it does: what is there says how it is taken.
pub fn pressed(resp: &Response) -> Option<Pos2> {
    let now = resp.is_pointer_button_down_on() && resp.ctx.input(|i| i.pointer.primary_pressed());
    resp.interact_pointer_pos().filter(|_| now)
}

/// How far the mouse has dragged `resp` since the last frame: the first time, since it was pressed.
pub fn by(resp: &Response) -> Vec2 {
    let first = resp.drag_started() && !(resp.sense.senses_click() && holds(&resp.ctx));
    let all = if first { resp.ctx.input(|i| i.pointer.total_drag_delta()) } else { None };
    all.unwrap_or_else(|| resp.drag_delta())
}

/// Where `resp`, a handle seen at `at`, is dragged: as far from the mouse as it was when it was
/// taken. It follows the mouse at once ([`point`]).
pub fn handle(resp: &Response, at: Pos2) -> Option<Pos2> {
    point(resp);
    if !resp.dragged_by(PointerButton::Primary) {
        return None;
    }
    let id = resp.id.with("taken beside");
    let from = resp.ctx.input(|i| i.pointer.press_origin());
    if resp.drag_started()
        && let Some(from) = from
    {
        resp.ctx.data_mut(|d| d.insert_temp(id, (at - from, false)));
    }
    let (beside, moved): (Vec2, bool) = resp.ctx.data(|d| d.get_temp(id))?;
    let to = resp.interact_pointer_pos()?;
    if !moved {
        if Some(to) == from {
            return None;
        }
        resp.ctx.data_mut(|d| d.insert_temp(id, (beside, true)));
    }
    Some(to + beside)
}

/// A slider for `v`, `dress`ed. Its handle taken beside its middle does not jump under the mouse;
/// anywhere else on the rail, it comes there.
pub fn slider<N: Numeric>(ui: &mut Ui, v: &mut N, range: RangeInclusive<N>, dress: impl for<'a> FnOnce(Slider<'a>) -> Slider<'a>) -> Response {
    rail(ui, true, v, range, false, dress)
}

/// [`slider`], only shown unless `on`.
pub fn slider_if<N: Numeric>(ui: &mut Ui, on: bool, v: &mut N, range: RangeInclusive<N>, dress: impl for<'a> FnOnce(Slider<'a>) -> Slider<'a>) -> Response {
    rail(ui, on, v, range, false, dress)
}

/// [`slider`], by times if `log` (both ends above 0).
pub fn slider_log<N: Numeric>(ui: &mut Ui, log: bool, v: &mut N, range: RangeInclusive<N>, dress: impl for<'a> FnOnce(Slider<'a>) -> Slider<'a>) -> Response {
    rail(ui, true, v, range, log, dress)
}

fn rail<N: Numeric>(ui: &mut Ui, on: bool, v: &mut N, range: RangeInclusive<N>, log: bool, dress: impl for<'a> FnOnce(Slider<'a>) -> Slider<'a>) -> Response {
    let before = *v;
    // Shown, it changes nothing either: what it holds may have more decimals than it shows, or come from elsewhere.
    let mut resp = ui.add_enabled(on, dress(Slider::new(v, range.clone()).logarithmic(log).clamping(egui::SliderClamping::Edits)));
    // Where egui draws the handle.
    let (lo, hi, x) = (range.start().to_f64(), range.end().to_f64(), before.to_f64());
    let share = if log { (x / lo).ln() / (hi / lo).ln() } else { (x - lo) / (hi - lo) };
    let radius = ui.text_style_height(&egui::TextStyle::Body).max(ui.spacing().interact_size.y) / 2.5;
    let half = if let HandleShape::Rect { aspect_ratio } = ui.visuals().handle_shape { radius * aspect_ratio } else { radius };
    let (left, width) = (resp.rect.left() + half, ui.spacing().slider_width - 2.0 * half);
    let middle = left + width * if share.is_finite() { share.clamp(0.0, 1.0) as f32 } else { 0.0 };
    // A little beside it, it is still what one aims at.
    let place = Rect::from_center_size(pos2(middle, resp.rect.center().y), vec2(2.0 * half + 6.0, 2.0 * radius + 2.0));
    let free = on && ui.rect_contains_pointer(place) && !ui.input(|i| i.pointer.any_down());
    let window = ui.ctx().viewport_id();
    let still = ui.ctx().with_plugin(|g: &mut Grip| {
        if free {
            g.knob = Some(Knob { window, place, middle });
        }
        g.beside.is_some_and(|b| b.window == window && !b.moved)
    });
    // Pressed and not moved: it changes nothing, not even to round it.
    if still == Some(true) && resp.dragged() {
        *v = before;
        resp.flags.remove(egui::response::Flags::CHANGED);
    }
    resp
}

/// How far (px) a magnet that catches from `most` px away pulls what is held, along each axis: none
/// at the start, so that it does not hold what is on it already, all once the mouse has gone twice
/// that far.
pub fn pull(ctx: &Context, most: f32) -> Vec2 {
    let reach = ctx.with_plugin(|g: &mut Grip| g.held.filter(|_| !g.hold).map(|h| h.reach)).flatten();
    reach.map_or(Vec2::splat(most), |r| (r / 2.0).min(Vec2::splat(most)))
}

/// [`pull`], for what is turned or sized: whichever way the mouse goes.
pub fn pull_any(ctx: &Context, most: f32) -> f32 {
    pull(ctx, f32::INFINITY).length().min(most)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use eframe::egui::Sense;

    /// A window with a handle 40 × 40 at the top left, and what the mouse does to it.
    struct Bench {
        ctx: Context,
        time: f64,
        rest: Option<f32>,
        clicks: usize,
        doubles: usize,
        starts: usize,
        /// Where the mouse is from where it pressed, as the handle sees it.
        gone: Option<Vec2>,
    }

    impl Bench {
        fn new(rest: Option<f32>, hold: bool) -> Bench {
            let ctx = Context::default();
            install(&ctx, hold);
            let mut b = Bench { ctx, time: 0.0, rest, clicks: 0, doubles: 0, starts: 0, gone: None };
            b.frame(0.0, vec![Event::PointerMoved(AT)]);
            b.frame(0.1, vec![]);
            b
        }

        fn frame(&mut self, after: f64, events: Vec<Event>) {
            self.time += after;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))), time: Some(self.time), events, ..Default::default() };
            let (mut clicked, mut double, mut started, mut gone) = (false, false, false, None);
            let rest = self.rest;
            let _ = self.ctx.clone().run_ui(input, |ui| {
                let resp = ui.interact(Rect::from_min_size(Pos2::ZERO, vec2(40.0, 40.0)), egui::Id::unique("handle"), Sense::click_and_drag());
                if let Some(rest) = rest {
                    take(&resp, rest);
                }
                (clicked, double, started) = (resp.clicked(), resp.double_clicked(), resp.drag_started());
                if resp.dragged() {
                    gone = ui.input(|i| i.pointer.total_drag_delta());
                }
            });
            self.clicks += usize::from(clicked);
            self.doubles += usize::from(double);
            self.starts += usize::from(started);
            self.gone = gone;
        }

        fn to(&mut self, after: f64, x: f32, y: f32) {
            self.frame(after, vec![Event::PointerMoved(AT + vec2(x, y))]);
        }

        fn button(&mut self, after: f64, x: f32, pressed: bool) {
            let pos = AT + vec2(x, 0.0);
            self.frame(after, vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
    }

    const AT: Pos2 = pos2(20.0, 20.0);

    #[test]
    fn a_point_held_follows_the_mouse_by_one_pixel() {
        let mut b = Bench::new(Some(0.0), false);
        b.button(0.1, 0.0, true);
        b.frame(0.25, vec![]);
        assert_eq!(b.gone, None, "nothing has moved");
        b.to(0.02, 1.0, 0.0);
        assert_eq!(b.gone, Some(vec2(1.0, 0.0)));
        b.to(0.02, 2.0, 0.0);
        b.button(0.02, 2.0, false);
        assert_eq!((b.starts, b.clicks), (1, 0));
    }

    #[test]
    fn a_quick_click_may_tremble_and_a_double_click_too() {
        let mut b = Bench::new(Some(0.0), false);
        for _ in 0..2 {
            b.button(0.1, 0.0, true);
            b.to(0.04, 2.0, 1.0);
            b.button(0.04, 2.0, false);
        }
        assert_eq!((b.starts, b.clicks, b.doubles), (0, 2, 1));
    }

    #[test]
    fn what_the_mouse_did_at_once_counts_even_if_it_then_stops() {
        let mut b = Bench::new(Some(0.0), false);
        b.button(0.1, 0.0, true);
        b.to(0.02, 3.0, 0.0);
        assert_eq!(b.gone, None);
        // It is asked for by itself, without the mouse.
        b.frame(0.2, vec![]);
        assert_eq!(b.gone, Some(vec2(3.0, 0.0)));
    }

    #[test]
    fn a_slow_click_on_a_clip_stays_one() {
        let mut b = Bench::new(Some(BODY), false);
        b.button(0.1, 0.0, true);
        b.to(0.4, 1.5, 0.0);
        b.button(0.1, 1.5, false);
        assert_eq!((b.starts, b.clicks), (0, 1));
        b.button(1.0, 0.0, true);
        b.to(0.4, 3.0, 0.0);
        assert_eq!(b.gone, Some(vec2(3.0, 0.0)));
    }

    #[test]
    fn it_waits_as_before_where_nothing_was_said_or_when_asked_to() {
        for (rest, hold) in [(None, false), (Some(0.0), true)] {
            let mut b = Bench::new(rest, hold);
            b.button(0.1, 0.0, true);
            b.to(0.3, 5.0, 0.0);
            assert_eq!(b.gone, None);
            b.to(0.02, 7.0, 0.0);
            assert_eq!(b.gone, Some(vec2(7.0, 0.0)));
        }
    }

    /// What a slider from 0 to 100, 200 px wide, says once its handle was pressed `beside` its middle
    /// and moved by each of `moves`; and whether it said it changed.
    fn slid(from: f32, beside: f32, moves: &[f32], log: bool) -> Vec<(f32, bool)> {
        let ctx = Context::default();
        install(&ctx, false);
        ctx.global_style_mut(|s| {
            s.spacing.slider_width = 200.0;
            s.visuals.handle_shape = HandleShape::Rect { aspect_ratio: 0.42 };
        });
        let (mut v, mut time, mut middle) = (from, 0.0, Pos2::ZERO);
        let mut said = Vec::new();
        let mut frame = |events: Vec<Event>, v: &mut f32| {
            time += 0.02;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 300.0))), time: Some(time), events, ..Default::default() };
            let mut changed = false;
            let _ = ctx.run_ui(input, |ui| {
                let range = if log { 1.0..=100.0 } else { 0.0..=100.0 };
                let r = slider_log(ui, log, v, range, |s| s);
                changed = r.changed();
                // Its handle, as egui draws it: with this, the test would see it drawn elsewhere.
                let half = ui.text_style_height(&egui::TextStyle::Body).max(ui.spacing().interact_size.y) / 2.5 * 0.42;
                let share = if log { v.ln() / 100f32.ln() } else { *v / 100.0 };
                middle = pos2(r.rect.left() + half + share * (200.0 - 2.0 * half), r.rect.center().y);
            });
            (middle, changed)
        };
        let at = frame(vec![], &mut v).0 + vec2(beside, 0.0);
        frame(vec![Event::PointerMoved(at)], &mut v);
        frame(vec![], &mut v);
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let changed = frame(vec![Event::PointerMoved(at), button(at, true)], &mut v).1;
        said.push((v, changed));
        for x in moves {
            let changed = frame(vec![Event::PointerMoved(at + vec2(*x, 0.0))], &mut v).1;
            said.push((v, changed));
        }
        let last = at + vec2(moves.last().copied().unwrap_or(0.0), 0.0);
        frame(vec![Event::PointerMoved(last), button(last, false)], &mut v);
        said.push((v, false));
        said
    }

    #[test]
    fn a_slider_that_is_only_shown_changes_nothing() {
        let ctx = Context::default();
        install(&ctx, false);
        for shown in [33.37f32, 180.0, -4.0] {
            let mut v = shown;
            for _ in 0..3 {
                let _ = ctx.run_ui(RawInput::default(), |ui| {
                    assert!(!slider(ui, &mut v, 0.0..=100.0, |s| s.max_decimals(0)).changed());
                });
            }
            assert_eq!(v, shown);
        }
    }

    #[test]
    fn a_slider_taken_beside_its_middle_does_not_jump() {
        for log in [false, true] {
            for beside in [-6.0, -3.0, 0.0, 2.5, 6.0] {
                let said = slid(37.31, beside, &[1.0, 20.0, 0.0], log);
                assert_eq!(said[0], (37.31, false), "pressed {beside} px beside");
                // One pixel of the mouse is one of the rail.
                let px = |v: f32| if log { v.ln() / 100f32.ln() * 192.0 } else { v / 100.0 * 192.0 };
                for (k, by) in [(1, 1.0), (2, 20.0), (3, 0.0)] {
                    assert!((px(said[k].0) - px(37.31) - by).abs() < 1.2, "{beside} px beside, moved by {by}: {:?}", said[k]);
                }
                assert_eq!(said[4].0, said[3].0, "released");
            }
        }
        // Away from its handle, it comes under the mouse.
        let said = slid(20.0, 100.0, &[], false);
        assert!((said[0].0 - 72.0).abs() < 1.5 && said[0].1, "{said:?}");
    }

    #[test]
    fn a_slider_let_go_in_another_window_is_not_held_any_more() {
        let (window, other) = (ViewportId::ROOT, ViewportId::from_hash_of("other"));
        let place = Rect::from_center_size(pos2(50.0, 10.0), vec2(20.0, 20.0));
        let mut g = Grip { knob: Some(Knob { window, place, middle: 50.0 }), ..Grip::default() };
        let mut told = |window, e: Event| {
            let mut events = [e];
            g.on_the_middle(window, &mut events);
            match events[0] {
                Event::PointerMoved(p) | Event::PointerButton { pos: p, .. } => p.x,
                _ => unreachable!(),
            }
        };
        let button = |x, pressed| Event::PointerButton { pos: pos2(x, 10.0), button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let at = |x| Event::PointerMoved(pos2(x, 10.0));
        assert_eq!([told(window, button(45.0, true)), told(window, at(46.0)), told(other, at(46.0))], [50.0, 51.0, 46.0]);
        assert_eq!([told(other, button(46.0, false)), told(window, at(46.0))], [46.0, 46.0]);
    }

    #[test]
    fn magnets_get_their_strength_on_the_way() {
        let mut b = Bench::new(Some(0.0), false);
        assert_eq!(pull(&b.ctx, 9.0), vec2(9.0, 9.0), "nothing held");
        b.button(0.1, 0.0, true);
        assert_eq!(pull(&b.ctx, 9.0), Vec2::ZERO);
        b.to(0.3, 4.0, 0.0);
        assert_eq!(pull(&b.ctx, 9.0), vec2(2.0, 0.0));
        b.to(0.1, 40.0, 0.0);
        b.to(0.1, 1.0, 0.0);
        assert_eq!(pull(&b.ctx, 9.0), vec2(9.0, 0.0), "it comes back to where it was as to anywhere else");
        assert_eq!(pull_any(&b.ctx, 9.0), 9.0);
        b.button(0.1, 1.0, false);
        assert_eq!(pull(&b.ctx, 9.0), vec2(9.0, 9.0));
        set_hold(&b.ctx, true);
        b.button(0.5, 0.0, true);
        assert_eq!(pull(&b.ctx, 9.0), vec2(9.0, 9.0), "as before");
    }
}
