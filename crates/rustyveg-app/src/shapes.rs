//! The shapes a curve can be given between two keyframes: the ready-made ones, three with handles, and
//! the user's own, drawn in the Curves panel and kept in `%APPDATA%\Rustyveg\curves.json` (not in capture
//! mode: automated checks do not touch the user's files). They are offered wherever a curve is chosen.
//! Also the shape copied from a part of a line, to give it to others.
//!
//! A shape is told by its two handles as parts of the time and of the way: it is the same from 0 to 100 % in
//! one second and from 3 to 2 dB in ten.

use eframe::egui;
use rveg_core::i18n::{self, n_};
use rveg_core::{Curve, Handles, tr};

use crate::curves::{Part, Scale};
use crate::{theme, user_file};

const FILE: &str = "curves.json";

/// Shapes with handles, besides those of [`Curve::ALL`]: name, what it does, parts of the time and of the way.
const DRAWN: [(&str, &str, [f64; 4]); 3] = [
    (n_("Strong"), n_("Very gentle at both ends, very fast in between"), [0.8, 0.0, 0.2, 1.0]),
    (n_("Overshoot"), n_("Goes a little too far, then comes back"), [0.34, 1.56, 0.64, 1.0]),
    (n_("Run-up"), n_("Steps back a little before it goes"), [0.36, 0.0, 0.66, -0.56]),
];

/// A shape: one of [`Curve::ALL`], or two handles (parts of the time and of the way).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Ready(Curve),
    Way([f64; 4]),
}

impl Shape {
    /// Those every editor has: each with its name and, if that is not enough, what it does.
    pub fn all() -> impl Iterator<Item = (Shape, &'static str, &'static str)> {
        let ready = Curve::ALL.into_iter().map(|c| (Shape::Ready(c), c.label(), ""));
        ready.chain(DRAWN.into_iter().map(|(name, about, way)| (Shape::Way(way), i18n::tr(name), i18n::tr(about))))
    }

    /// That of a part of a line; `None`: its two ends are as high, there is no way to speak of.
    pub fn of(part: &Part) -> Option<Shape> {
        if part.a.curve != Curve::Hold && part.is_level() {
            return None;
        }
        Some(if let Curve::Free(_) = part.a.curve { Shape::Way(part.way()?) } else { Shape::Ready(part.a.curve) })
    }

    /// On this part of a line.
    pub fn on(self, part: &Part, scale: &Scale) -> Curve {
        match self {
            Shape::Ready(c) => c,
            Shape::Way(way) => part.shaped(scale, way),
        }
    }

    /// Whether this part has it. Where nothing changes, all of them look the same: the one it was given.
    pub fn is_on(self, part: &Part, scale: &Scale) -> bool {
        match self {
            Shape::Ready(c) => part.a.curve == c,
            Shape::Way(_) => part.is_like(self.on(part, scale)),
        }
    }

    /// Between two keyframes at these heights ([`rveg_core::Lerp::height`]); 0 and 1 for what is not a number.
    pub fn between(self, (low, high): (f64, f64)) -> Curve {
        match self {
            Shape::Ready(c) => c,
            Shape::Way([x1, y1, x2, y2]) => Curve::Free(Handles::new([x1, y1 * (high - low)], [x2, (y2 - 1.0) * (high - low)])),
        }
    }

    /// Whether `curve` is it between these heights.
    pub fn is(self, curve: Curve, (low, high): (f64, f64)) -> bool {
        match (self.between((low, high)), curve) {
            (Curve::Free(a), Curve::Free(b)) => {
                let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() <= 1e-3 * (high - low).abs();
                near(a.leave(), b.leave()) && near(a.arrive(), b.arrive())
            }
            (a, b) => a == b,
        }
    }

    /// The part of the way gone at each part of the time.
    pub fn way(self, x: f64) -> f64 {
        self.between((0.0, 1.0)).shape(x)
    }

    /// Whether it leaves the way between its two keyframes: a speed never does.
    pub fn goes_past(self) -> bool {
        matches!(self, Shape::Way([_, y1, _, y2]) if [y1, y2].iter().any(|y| !(-1e-3..=1.0 + 1e-3).contains(y)))
    }

    /// Those that go past a keyframe say nothing of a speed.
    pub fn fits(self, scale: &Scale) -> bool {
        *scale != Scale::Speed || !self.goes_past()
    }
}

/// One of the user's shapes.
#[derive(Clone, Debug, PartialEq)]
pub struct Own {
    pub name: String,
    pub shape: Shape,
}

#[derive(Default)]
pub struct Shapes {
    loaded: bool,
    list: Vec<Own>,
    pub copied: Option<Shape>,
    /// The Curves panel shows how fast what it draws goes.
    pace: bool,
    /// Name typed in "Keep this shape…", and the last frame that menu was shown.
    draft: String,
    menu_frame: u64,
}

impl Shapes {
    /// The user's own.
    pub fn own(&self) -> &[Own] {
        &self.list
    }

    pub fn load(&mut self) {
        if !std::mem::replace(&mut self.loaded, true)
            && let Some(text) = user_file::read(FILE)
        {
            self.read(&text);
        }
    }

    /// What is not a shape is left out.
    fn read(&mut self, text: &str) {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return };
        let own = |v: &serde_json::Value| {
            let way: [f64; 4] = v["handles"].as_array()?.iter().map(serde_json::Value::as_f64).collect::<Option<Vec<f64>>>()?.try_into().ok()?;
            // Far past them, a curve would only be a spike.
            let good = way.iter().all(|n| n.is_finite() && n.abs() <= 16.0);
            good.then(|| Some(Own { name: v["name"].as_str()?.to_owned(), shape: Shape::Way(way) }))?
        };
        self.list = json["shapes"].as_array().map(|l| l.iter().filter_map(own).collect()).unwrap_or_default();
        self.pace = json["pace"].as_bool().unwrap_or(false);
    }

    fn text(&self) -> String {
        let shapes = self.list.iter().filter_map(|o| if let Shape::Way(way) = o.shape { Some(serde_json::json!({ "name": o.name, "handles": way })) } else { None });
        serde_json::to_string_pretty(&serde_json::json!({ "shapes": shapes.collect::<Vec<_>>(), "pace": self.pace })).unwrap_or_default()
    }

    fn save(&self) {
        user_file::save(FILE, &self.text());
    }

    /// Keeps `shape` as `name` (instead of the one of this name, in its place).
    pub fn keep(&mut self, name: &str, shape: Shape) {
        self.load();
        let own = Own { name: name.trim().to_owned(), shape };
        match self.list.iter_mut().find(|o| o.name == own.name) {
            Some(o) => *o = own,
            None => self.list.push(own),
        }
        self.save();
    }

    pub fn remove(&mut self, name: &str) {
        self.list.retain(|o| o.name != name);
        self.save();
    }

    pub fn pace(&self) -> bool {
        self.pace
    }

    pub fn show_pace(&mut self, on: bool) {
        self.pace = on;
        self.save();
    }

    /// What a "Keep this shape…" menu shows. Returns the name it was kept as.
    pub fn keep_menu(&mut self, ui: &mut egui::Ui, shape: Shape) -> Option<String> {
        let suggestion = (1..).map(|n| tr!("Shape {n}", n = n)).find(|name| self.list.iter().all(|o| o.name != *name)).unwrap_or_default();
        let list = &self.list;
        let name = theme::name_menu(ui, &mut self.draft, &mut self.menu_frame, &suggestion, |name| list.iter().any(|o| o.name == name))?;
        self.keep(&name, shape);
        Some(name)
    }

    /// Whether `shape` can be kept: it has handles, and is not there yet.
    pub fn is_new(&self, shape: Shape) -> bool {
        let same = |a: [f64; 4], b: [f64; 4]| a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 2e-3);
        let known = |s: Shape, way: [f64; 4]| matches!(s, Shape::Way(w) if same(w, way));
        matches!(shape, Shape::Way(way) if !Shape::all().any(|s| known(s.0, way)) && !self.list.iter().any(|o| known(o.shape, way)))
    }
}

/// The rows of the user's own shapes in a menu where a curve is chosen; `is`: whether what is there has it. Those
/// that go `past` its keyframes, only where something can.
pub fn rows(ui: &mut egui::Ui, own: &[Own], past: bool, falling: bool, is: impl Fn(Shape) -> bool) -> Option<Shape> {
    let mut chosen = None;
    let mut row = |ui: &mut egui::Ui, o: &Own| {
        if crate::timeline::shape_row(ui, |x| o.shape.way(x), &o.name, is(o.shape), falling).clicked() {
            chosen = Some(o.shape);
        }
    };
    let fit: Vec<&Own> = own.iter().filter(|o| past || !o.shape.goes_past()).collect();
    if fit.len() <= 6 {
        fit.into_iter().for_each(|o| row(ui, o));
    } else {
        ui.menu_button(tr!("My shapes"), |ui| egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| fit.into_iter().for_each(|o| row(ui, o))));
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_shapes_are_kept_replaced_and_deleted() {
        let mut shapes = Shapes::default();
        let (snap, slow) = (Shape::Way([0.9, 0.1, 0.1, 0.9]), Shape::Way([0.5, 0.0, 0.5, 1.4]));
        assert!(shapes.is_new(snap) && !shapes.is_new(Shape::Ready(Curve::Smooth)));
        shapes.keep(" Snap ", snap);
        shapes.keep("Slow", slow);
        shapes.keep("Snap", slow);
        assert_eq!(shapes.own().iter().map(|o| (o.name.as_str(), o.shape)).collect::<Vec<_>>(), [("Snap", slow), ("Slow", slow)]);
        assert!(!shapes.is_new(slow) && shapes.is_new(snap));
        shapes.show_pace(true);
        let mut again = Shapes::default();
        again.read(&shapes.text());
        assert_eq!((again.own(), again.pace()), (shapes.own(), true));
        shapes.remove("Snap");
        assert_eq!(shapes.own().len(), 1);
        // A damaged file gives what it can.
        again.read(r#"{"shapes": [{"name": "a", "handles": [0, 1]}, {"handles": [0, 0, 1, 1]}, {"name": "b", "handles": [0.2, 0, 1e300, 1]}, {"name": "c", "handles": [0.2, 0, 1, 1]}, 7]}"#);
        assert_eq!(again.own().iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["c"]);
        again.read("not a file");
        assert_eq!(again.own().len(), 1);
    }

    #[test]
    fn a_shape_is_the_same_whatever_the_heights() {
        let shape = Shape::Way([0.7, 0.05, 0.3, 1.2]);
        for (low, high) in [(0.0, 1.0), (-3.0, 12.0), (5.0, 1.0)] {
            let curve = shape.between((low, high));
            assert!(shape.is(curve, (low, high)) && !shape.is(Curve::Smooth, (low, high)) && !Shape::Ready(Curve::Slow).is(curve, (low, high)));
            let Curve::Free(h) = curve else { panic!() };
            for i in 0..=20 {
                let x = i as f64 / 20.0;
                let at = (h.at(low, high, x) - low) / (high - low);
                assert!((at - shape.way(x)).abs() < 1e-5, "{at} at {x}");
            }
        }
        assert!(shape.goes_past() && !Shape::Way([0.8, 0.0, 0.2, 1.0]).goes_past());
    }
}
