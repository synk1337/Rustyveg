//! What keyframes can move in a color grade ([`crate::color_ui`]): its numbers, its wheels, how strong each
//! correction layer is and its windows, for the Curves panel ([`crate::curves`]). The names, the ranges and
//! the usual values are said here once, for both panels.

use rveg_core::i18n::{self, n_, trc};
use rveg_core::{Envelope, Time, tr};
use rveg_engine::{Project, edit};
use rveg_video::color::{GREY_CCT, Grade, Wheel};

use crate::app::FxTarget;
use crate::color_ui::{grade_of, slot};
use crate::curves::{Scale, Value, What, Which};
use crate::layers_ui::layer_name;
use crate::masks;

/// A number of a grade.
pub struct Dial {
    /// The one of [`Grade::NUMBERS`].
    pub id: &'static str,
    label: &'static str,
    about: &'static str,
    pub min: f32,
    pub max: f32,
    /// What changes nothing.
    pub usual: f32,
    pub digits: usize,
}

const fn dial(id: &'static str, label: &'static str, about: &'static str, (min, max, usual): (f32, f32, f32), digits: usize) -> Dial {
    Dial { id, label, about, min, max, usual, digits }
}

/// In the order of the panel. The last one is how much of the LUT.
pub const DIALS: [Dial; 9] = [
    dial("exposure", n_("Exposure"), n_("In stops, on real light (before rendering)"), (-4.0, 4.0, 0.0), 2),
    dial("temperature", n_("Temperature"), n_("Warm (+) or cool (−). The eyedropper sets it from a gray"), (-2.0, 2.0, 0.0), 2),
    dial("tint", n_("Tint"), n_("Magenta (+) or green (−)"), (-2.0, 2.0, 0.0), 2),
    dial("contrast", n_("Contrast"), n_("Around the pivot"), (0.0, 2.0, 1.0), 2),
    dial("pivot", n_("Pivot"), n_("The level contrast doesn't move (0.41 = 18% gray)"), (0.2, 0.65, GREY_CCT), 3),
    dial("saturation", n_("Saturation"), n_("0 = black and white; luminance is preserved"), (0.0, 2.0, 1.0), 2),
    dial("vibrance", n_("Vibrance"), n_("Saturates mostly the dull colors (skin tones stay natural)"), (-1.0, 1.0, 0.0), 2),
    dial("intensity", n_("Intensity"), n_("Mix with the original image (layers included)"), (0.0, 1.0, 1.0), 2),
    dial("lut", n_("LUT intensity"), n_("LUT amount"), (0.0, 1.0, 1.0), 2),
];

impl Dial {
    pub fn name(&self) -> &'static str {
        i18n::tr(self.label)
    }

    pub fn about(&self) -> &'static str {
        i18n::tr(self.about)
    }
}

/// The name of a wheel ([`Grade::WHEELS`]), and what it does.
pub fn wheel_name(id: &str) -> (&'static str, &'static str) {
    match id {
        "lift" => (tr!("Lift"), tr!("The blacks (white doesn't move)")),
        "gamma" => (tr!("Gamma"), tr!("The midtones (black and white don't move)")),
        "gain" => (tr!("Gain"), tr!("The whites (black doesn't move)")),
        "shadows" => (tr!("Shadows"), tr!("Only the shadows (below the low range)")),
        "midtones" => (tr!("Midtones"), tr!("Between the two ranges")),
        "highlights" => (tr!("Highlights"), tr!("Above the high range")),
        _ => (trc("color wheel", "Offset"), tr!("The whole image, in log (like exposure and tint combined)")),
    }
}

/// How strong a layer is: not a number of its correction.
const OPACITY: &str = "opacity";

/// Whether `of` can have a grade.
fn has_colors(p: &Project, of: FxTarget) -> bool {
    match of {
        FxTarget::Event(id) => edit::video_event(p, id).is_some(),
        FxTarget::VideoTrack(id) => p.video_tracks.iter().any(|t| t.id == id),
        FxTarget::VideoOutput => true,
        _ => false,
    }
}

/// The grade of `of`, or the one that changes nothing if it has none yet.
fn grade(p: &Project, of: FxTarget) -> Option<Grade> {
    has_colors(p, of).then(|| grade_of(p, of).cloned().unwrap_or_default())
}

fn number<'a>(g: &'a Grade, layer: Option<usize>, name: &str) -> Option<&'a Envelope<f32>> {
    match layer {
        None => g.number(name),
        Some(i) if name == OPACITY => Some(&g.layers.get(i)?.opacity),
        Some(i) => g.layers.get(i)?.correction.number(name),
    }
}

fn wheel<'a>(g: &'a Grade, layer: Option<usize>, name: &str) -> Option<&'a Envelope<Wheel>> {
    match layer {
        None => g.wheel(name),
        Some(i) => g.layers.get(i)?.correction.wheel(name),
    }
}

/// The setting `what` of the grade of `of`; `None`: it is not one, or not there.
pub fn read(p: &Project, of: FxTarget, what: &What) -> Option<Value> {
    let g = grade(p, of)?;
    match what {
        What::Color { layer, name } => number(&g, *layer, name).cloned().map(Value::Number),
        What::Wheel { layer, name } => wheel(&g, *layer, name).cloned().map(Value::Wheel),
        What::Window { layer, nth } => g.layers.get(*layer)?.windows.get(*nth).cloned().map(|w| Value::Mask(Box::new(w))),
        _ => None,
    }
}

/// It becomes `value`; a clip without a grade gets one.
pub fn write(p: &mut Project, of: FxTarget, what: &What, value: Value) {
    let Some(slot) = slot(p, of) else { return };
    let g = slot.get_or_insert_with(Grade::default);
    match (what, value) {
        (What::Color { layer, name }, Value::Number(v)) => {
            let own = match layer {
                None => g.number_mut(name),
                Some(i) if *name == OPACITY => g.layers.get_mut(*i).map(|l| &mut l.opacity),
                Some(i) => g.layers.get_mut(*i).and_then(|l| l.correction.number_mut(name)),
            };
            if let Some(own) = own {
                *own = v;
            }
        }
        (What::Wheel { layer, name }, Value::Wheel(v)) => {
            let own = if let Some(i) = layer { g.layers.get_mut(*i).map(|l| &mut l.correction) } else { Some(g) };
            if let Some(own) = own.and_then(|g| g.wheel_mut(name)) {
                *own = v;
            }
        }
        (What::Window { layer, nth }, Value::Mask(w)) => {
            if let Some(own) = g.layers.get_mut(*layer).and_then(|l| l.windows.get_mut(*nth)) {
                *own = *w;
            }
        }
        _ => {}
    }
}

/// A setting of a grade, to show: its name and that of what it belongs to.
pub struct Setting {
    pub what: What,
    pub scale: Scale,
    pub name: String,
    pub group: String,
    pub moves: bool,
    /// Worth offering: all those of the grade itself, those of a layer that does something with them.
    used: bool,
}

/// Every setting of the grade of `of`.
fn all(p: &Project, of: FxTarget) -> Vec<Setting> {
    let Some(g) = grade(p, of) else { return Vec::new() };
    let mut found = Vec::new();
    let part = |min: f32, max: f32, usual: f32| Scale::Setting { min, max, step: 0.0, usual, unit: "", plugin: None };
    let correction = |found: &mut Vec<Setting>, c: &Grade, layer: Option<usize>, group: &str| {
        for d in &DIALS {
            // A layer is dosed by its opacity.
            let Some(env) = c.number(d.id).filter(|_| layer.is_none() || d.id != "intensity") else { continue };
            let used = layer.is_none() || *env != Envelope::constant(d.usual);
            found.push(Setting { what: What::Color { layer, name: d.id }, scale: part(d.min, d.max, d.usual), name: d.name().to_owned(), group: group.to_owned(), moves: env.is_animated(), used });
        }
        for id in Grade::WHEELS {
            let Some(env) = c.wheel(id) else { continue };
            let used = layer.is_none() || *env != Envelope::constant(Wheel::ZERO);
            found.push(Setting { what: What::Wheel { layer, name: id }, scale: Scale::Way, name: wheel_name(id).0.to_owned(), group: group.to_owned(), moves: env.is_animated(), used });
        }
    };
    correction(&mut found, &g, None, tr!("Color grade"));
    for (i, l) in g.layers.iter().enumerate() {
        let group = layer_name(l, i);
        found.push(Setting { what: What::Color { layer: Some(i), name: OPACITY }, scale: Scale::Opacity, name: tr!("Opacity").to_owned(), group: group.clone(), moves: l.opacity.is_animated(), used: true });
        correction(&mut found, &l.correction, Some(i), &group);
        for (nth, w) in l.windows.iter().enumerate() {
            let shape = masks::shape_name(w);
            let name = if l.windows.len() > 1 { format!("{shape} {}", nth + 1) } else { shape.to_owned() };
            found.push(Setting { what: What::Window { layer: i, nth }, scale: Scale::Way, name, group: group.clone(), moves: w.shape.is_animated() || w.path.is_animated(), used: false });
        }
    }
    found
}

/// The settings of the grade of `of` that move, and the one asked for (`also`).
pub fn moving(p: &Project, of: FxTarget, also: Option<&Which>) -> Vec<Setting> {
    let asked = also.filter(|w| w.of == of).map(|w| &w.what);
    // Most clips have none.
    if grade_of(p, of).is_none() && !asked.is_some_and(What::is_color) {
        return Vec::new();
    }
    let mut found = all(p, of);
    found.retain(|s| s.moves || asked == Some(&s.what));
    found
}

/// Those that do not move and could.
pub fn still(p: &Project, of: FxTarget) -> Vec<Setting> {
    let mut found = all(p, of);
    found.retain(|s| s.used && !s.moves);
    found
}

/// How far apart two wheels are.
pub fn away(a: &Wheel, b: &Wheel) -> f64 {
    f64::from((a.x - b.x).hypot(a.y - b.y).hypot(a.master - b.master))
}

/// For the captures: the setting called `name`, or `LAYER.name`.
pub fn called(name: &str) -> Option<What> {
    let (layer, name) = match name.split_once('.') {
        Some((n, name)) => (Some(n.parse::<usize>().ok()?), name),
        None => (None, name),
    };
    if layer.is_some() && name == OPACITY {
        return Some(What::Color { layer, name: OPACITY });
    }
    let number = Grade::NUMBERS.into_iter().find(|n| *n == name).map(|name| What::Color { layer, name });
    number.or_else(|| Grade::WHEELS.into_iter().find(|n| *n == name).map(|name| What::Wheel { layer, name }))
}

/// For the captures: a setting goes there and back over the clip `id`.
pub fn automate(p: &mut Project, id: rveg_engine::Id, what: &What) {
    let of = FxTarget::Event(id);
    let Some((length, mut value)) = edit::video_event(p, id).map(|e| e.length).zip(read(p, of, what)) else { return };
    let at = |part: f64| Time((length.0 as f64 * part) as i64);
    match (&mut value, what) {
        (Value::Number(env), What::Color { name, .. }) => {
            let (low, high) = DIALS.iter().find(|d| d.id == *name).map_or((0.0, 1.0), |d| (d.usual, d.usual + 0.6 * (d.max - d.usual)));
            let points = [(0.15, low), (0.5, high), (0.85, low)];
            *env = Envelope::from_keys(points.map(|(t, v)| rveg_core::Keyframe::new(at(t), v, rveg_core::Curve::Smooth)));
        }
        (Value::Wheel(env), _) => {
            let points = [(0.15, Wheel::ZERO), (0.5, Wheel { x: -0.3, y: 0.4, master: 0.1 }), (0.85, Wheel::ZERO)];
            *env = Envelope::from_keys(points.map(|(t, v)| rveg_core::Keyframe::new(at(t), v, rveg_core::Curve::Smooth)));
        }
        _ => {}
    }
    write(p, of, what, value);
}

#[cfg(test)]
mod tests {
    use rveg_core::{Curve, Keyframe};
    use rveg_video::color::LutRef;
    use rveg_video::secondary::{Layer, Window, WindowKind};

    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    #[test]
    fn every_number_has_its_dial() {
        assert_eq!(DIALS.each_ref().map(|d| d.id), Grade::NUMBERS);
        let whole = Grade { lut: Some(LutRef { path: String::new(), intensity: Envelope::constant(1.0), stage: Default::default() }), ..Grade::default() };
        for d in &DIALS {
            assert!(d.min < d.max && (d.min..=d.max).contains(&d.usual));
            assert_eq!(whole.number(d.id).unwrap().value_at(Time::ZERO), d.usual, "{}", d.id);
        }
    }

    #[test]
    fn what_is_read_is_written_back_where_it_was() {
        let mut p = rveg_engine::demo::build();
        let id = p.video_tracks[1].events[0].id;
        let of = FxTarget::Event(id);
        edit::video_event_mut(&mut p, id).unwrap().grade = None;
        assert!(moving(&p, of, None).is_empty());
        assert!(!still(&p, of).is_empty(), "a clip without a grade can get one");
        // Looking at it gives it none.
        assert!(grade_of(&p, of).is_none());
        let up = || Envelope::from_keys([Keyframe::new(s(0.0), 0.2, Curve::Linear), Keyframe::new(s(1.0), 0.9, Curve::Linear)]);
        let turn = || Envelope::from_keys([Keyframe::new(s(0.0), Wheel::ZERO, Curve::Linear), Keyframe::new(s(1.0), Wheel { x: 0.5, y: 0.0, master: 0.0 }, Curve::Linear)]);
        write(&mut p, of, &What::Color { layer: None, name: "exposure" }, Value::Number(up()));
        let layer = Layer { windows: vec![Window::new(WindowKind::Ellipse)], ..Layer::default() };
        slot(&mut p, of).unwrap().as_mut().unwrap().layers = vec![Layer::default(), layer];
        write(&mut p, of, &What::Color { layer: Some(1), name: OPACITY }, Value::Number(up()));
        write(&mut p, of, &What::Wheel { layer: Some(1), name: "gain" }, Value::Wheel(turn()));
        let g = grade_of(&p, of).unwrap();
        assert_eq!((&g.exposure, &g.layers[1].opacity, &g.layers[1].correction.gain), (&up(), &up(), &turn()));
        let names: Vec<What> = moving(&p, of, None).into_iter().map(|s| s.what).collect();
        assert_eq!(names, [What::Color { layer: None, name: "exposure" }, What::Color { layer: Some(1), name: OPACITY }, What::Wheel { layer: Some(1), name: "gain" }]);
        for what in &names {
            let value = read(&p, of, what).unwrap();
            let before = p.clone();
            write(&mut p, of, what, value);
            assert_eq!(p, before);
        }
        // One asked for is shown though it does not move; of a layer that is gone, nothing.
        let asked = Which { of, what: What::Color { layer: None, name: "contrast" } };
        assert!(moving(&p, of, Some(&asked)).iter().any(|s| s.what == asked.what && !s.moves));
        assert!(read(&p, of, &What::Color { layer: Some(7), name: "contrast" }).is_none());
        // A sound has no colors.
        assert!(read(&p, FxTarget::Master, &What::Color { layer: None, name: "contrast" }).is_none());
    }
}
